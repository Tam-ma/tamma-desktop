//! Wave 13D: `tamma accounts setup | login | models | probe` against an in-process daemon
//! whose provider hub runs deterministic scripted drivers (no binaries, accounts or network).
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::*;
use serde_json::{json, Value};
use tamma_providers::driver::ProviderError;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::setup::{AuthState, AuthStatus, LoginOutcome, LoginProgress};
use tamma_providers::usage::{Provenance, UsageSnapshot, UsageWindow, WindowKind};
use tamma_providers::{AmbientEnv, HubConfig};
use tammad::{DaemonConfig, RunningDaemon};

async fn start(home: &Home, factory: &Arc<ScriptedFactory>) -> RunningDaemon {
    let mut config = DaemonConfig::new(home.root.clone());
    config.inject_tamma_mcp = false;
    config.providers = HubConfig {
        providers_dir: home.path().join("providers"),
        factory: factory.clone(),
        clock: Arc::new(tamma_providers::clock::SystemClock),
        ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
        default_mcp_servers: Vec::new(),
        secrets: None,
        env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
        sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
    };
    tammad::start(config).await.unwrap()
}

fn out_text(out: &std::process::Output) -> (String, String) {
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn window(id: &str, kind: WindowKind, pct: f64) -> UsageWindow {
    UsageWindow {
        id: id.into(),
        kind,
        label: id.into(),
        used_percent: pct,
        resets_at_ms: None,
        window_duration_mins: None,
        model_scope: None,
        group: None,
        provenance: Provenance::UpstreamProbe,
    }
}

#[tokio::test]
async fn accounts_setup_login_models_and_probe() {
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let daemon = start(&home, &factory).await;
    let mut c = client(&daemon).await;
    c.call(
        "provider.account.register",
        json!({"instance_id": "work", "driver": "claude", "account": "work",
               "models": ["claude-opus-5-5"],
               "plan_limits": [{"id": "plan-weekly", "period": "weekly", "unit": "requests", "cap": 100}]}),
    )
    .await
    .unwrap();
    let shim = factory.account("work");

    // setup: a signed-out account reports a sign-in step and is not ready.
    shim.set_auth(AuthStatus::new(AuthState::Required, "not signed in"));
    let out = tamma_async(home.path(), &["accounts", "setup", "work"]).await;
    let (stdout, stderr) = out_text(&out);
    assert_eq!(code(&out), 0, "{stdout}\n{stderr}");
    assert!(stdout.contains("needs setup"), "{stdout}");
    assert!(stdout.contains("sign-in   required"), "{stdout}");
    let out = tamma_async(home.path(), &["--json", "accounts", "setup", "work"]).await;
    let v = stdout_json(&out);
    assert_eq!(v["command"], "accounts.setup");
    assert_eq!(v["setup"]["ready"], false);
    assert_eq!(shim.counters().logins, 0, "setup never starts a sign-in");

    // login: start then poll until the official flow completes; the device code is shown.
    shim.script_login(
        LoginProgress {
            verification_uri: Some("https://example.com/device".into()),
            user_code: Some("WXYZ-1234".into()),
            message: None,
            awaiting_code: None,
        },
        Ok(LoginOutcome {
            verified: true,
            detail: "signed in".into(),
            models: Vec::new(),
        }),
    );
    let gate = shim.clone();
    let release = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        gate.release_login();
    });
    let out = tamma_async(home.path(), &["--json", "accounts", "login", "work"]).await;
    release.await.unwrap();
    let (stdout, stderr) = out_text(&out);
    assert_eq!(code(&out), 0, "{stdout}\n{stderr}");
    let v = stdout_json(&out);
    assert_eq!(v["login"]["status"], "completed", "{v}");
    assert!(stderr.contains("https://example.com/device"), "{stderr}");
    assert!(stderr.contains("WXYZ-1234"), "{stderr}");
    let out = tamma_async(home.path(), &["accounts", "login", "work", "--status"]).await;
    assert_eq!(code(&out), 0);
    assert!(out_text(&out).0.contains("completed"));

    // A failed sign-in exits with the auth code.
    shim.script_login(
        LoginProgress::default(),
        Err(ProviderError::new(
            tamma_providers::driver::ErrorKind::AuthExpired,
            "denied",
        )),
    );
    shim.release_login();
    let out = tamma_async(home.path(), &["accounts", "login", "work"]).await;
    assert_eq!(code(&out), 4, "{:?}", out_text(&out));

    // models: stored catalog, then an explicit refresh.
    let out = tamma_async(home.path(), &["accounts", "models", "work"]).await;
    assert!(out_text(&out).0.contains("claude-opus-5-5"));
    shim.set_models(Ok(vec![
        "claude-opus-5-5".into(),
        "claude-haiku-5-5".into(),
    ]));
    let out = tamma_async(
        home.path(),
        &["--json", "accounts", "models", "work", "--refresh"],
    )
    .await;
    let v = stdout_json(&out);
    assert_eq!(v["models"], json!(["claude-opus-5-5", "claude-haiku-5-5"]));
    assert_eq!(v["changed"], true);

    // probe: Tier 1 live windows, Tier 3 local plan limits, grouped by tier.
    let mut snap = UsageSnapshot::new(1_700_000_000_000);
    snap.windows = vec![
        window("session", WindowKind::Session, 42.0),
        window("weekly", WindowKind::Weekly, 7.0),
    ];
    shim.set_probe(Ok(snap));
    let out = tamma_async(home.path(), &["accounts", "probe", "work"]).await;
    let (stdout, stderr) = out_text(&out);
    assert_eq!(code(&out), 0, "{stdout}\n{stderr}");
    let t1 = stdout.find("Tier 1 · Live").unwrap();
    let t2 = stdout.find("Tier 2 · Observed").unwrap();
    let t3 = stdout.find("Tier 3 · Local Plan").unwrap();
    assert!(t1 < t2 && t2 < t3);
    assert!(stdout[t1..t2].contains("42%"), "{stdout}");
    assert!(stdout[t3..].contains("Plan cap"), "{stdout}");
    let out = tamma_async(home.path(), &["--json", "accounts", "probe", "work"]).await;
    let v = stdout_json(&out);
    let windows = v["probe"]["usage"]["windows"].as_array().unwrap();
    assert!(windows.iter().any(|w: &Value| w["badge"] == "Live"));

    // Unknown accounts map to the not-found exit code.
    let out = tamma_async(home.path(), &["accounts", "setup", "nope"]).await;
    assert_eq!(code(&out), 6);
    daemon.shutdown().await;
}
