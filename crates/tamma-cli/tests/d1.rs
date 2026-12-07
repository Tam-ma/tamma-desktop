//! Epic D1 integration suite against a real `tammad`: cold bootstrap and the concurrent
//! single-launcher lock (D1-1), headless scripting parity and `--json` contracts (D1-2),
//! control-plane families with honest degraded paths (D1-4), and CLI ↔ Desktop handoff
//! continuity (D1-5).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::process::Stdio;

use common::*;
use serde_json::{json, Value};
use tamma_saqr::client::PairingClient;
use tamma_saqr::keys::{DeviceKeys, HostKeyBundle};
use tamma_saqr::qr::PairingQr;
use tamma_saqr::util::now_ms;

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_attach_claims_a_free_workflow_terminal_and_releases_it() {
    use tamma_cli::{commands::Ctx, governance::CODE_USER_SESSION_REQUIRED, handoff::PtyLease};

    let home = Home::new();
    let workspace = tempfile::tempdir().unwrap();
    let mut config = tammad::DaemonConfig::new(home.root.clone());
    config.workspace_roots.push(workspace.path().into());
    let daemon = tammad::start(config).await.unwrap();
    let mut desktop = client(&daemon).await;
    seed(&mut desktop).await;
    let terminal = desktop
        .call(
            "pty.spawn",
            json!({"cwd": workspace.path(), "argv": ["/bin/sh"], "workflow_id": "wf-1"}),
        )
        .await
        .unwrap();
    let id = terminal["terminal"]["terminal_id"].as_str().unwrap();

    let attached = ok(&tamma_async(
        home.path(),
        &["attach", "wf-1", "--pty", id, "--no-tui", "--json"],
    )
    .await);
    assert_eq!(attached["lease"]["release"]["released"], true);
    let first_fence = attached["lease"]["grant"]["fence"].as_u64().unwrap();
    let claim = json!({"terminal_id": id});
    let desktop_grant = desktop
        .call("pty.lease.acquire", claim.clone())
        .await
        .unwrap();
    assert!(desktop_grant["fence"].as_u64().unwrap() > first_fence);

    let ctx = Ctx {
        root: home.root.clone(),
        bootstrap: false,
    };
    assert!(PtyLease::acquire(&ctx, id).await.is_err());
    assert_eq!(
        desktop
            .call("pty.lease.release", claim.clone())
            .await
            .unwrap()["released"],
        true
    );

    let lease = PtyLease::acquire(&ctx, id).await.unwrap();
    let held = desktop
        .call("pty.lease.acquire", claim.clone())
        .await
        .unwrap_err();
    assert_eq!(held.rpc().unwrap().data.as_ref().unwrap()["reason"], "held");
    let mut other = ctx.session().await.unwrap().client;
    for (method, params) in [
        (
            "pty.lease.acquire",
            json!({"terminal_id": id, "takeover": true}),
        ),
        (
            "pty.write",
            json!({"terminal_id": id, "fence": lease.grant["fence"], "frame": 1, "data": "\n"}),
        ),
    ] {
        let denied = other.call(method, params).await.unwrap_err();
        assert_eq!(
            denied.rpc().unwrap().data.as_ref().unwrap()["code"],
            CODE_USER_SESSION_REQUIRED
        );
    }
    let released = other
        .call(
            "pty.lease.handoff",
            json!({"terminal_id": id, "action": "release"}),
        )
        .await
        .unwrap();
    assert_eq!(released["released"], false);
    let fence = lease.grant["fence"].as_u64().unwrap();
    assert_eq!(lease.release().await.unwrap()["released"], true);
    let next = desktop.call("pty.lease.acquire", claim).await.unwrap();
    assert!(next["fence"].as_u64().unwrap() > fence);
    daemon.shutdown().await;
}

fn ok(out: &std::process::Output) -> Value {
    assert_eq!(
        code(out),
        0,
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    stdout_json(out)
}

/// Stops a daemon the CLI spawned, even if an assertion fails.
struct StopOnDrop(std::path::PathBuf);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let _ = tamma(&self.0, &["daemon", "stop"]);
    }
}

/// D1-1 AC3/AC4: ten simultaneous cold-start clients converge on exactly one daemon, and
/// exactly one of them performed the launch (the others waited on the bootstrap lock and
/// re-probed instead of spawning).
#[test]
fn concurrent_cold_bootstrap_converges_on_one_daemon() {
    let home = Home::new();
    let _guard = StopOnDrop(home.path().to_path_buf());
    let children: Vec<_> = (0..10)
        .map(|_| {
            tamma_cmd(home.path(), &["status", "--json"])
                .env_remove("TAMMA_NO_BOOTSTRAP")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let outs: Vec<Value> = children
        .into_iter()
        .map(|c| ok(&c.wait_with_output().unwrap()))
        .collect();
    let pids: BTreeSet<u64> = outs
        .iter()
        .map(|v| v["daemon"]["pid"].as_u64().unwrap())
        .collect();
    assert_eq!(
        pids.len(),
        1,
        "clients attached to different daemons: {pids:?}"
    );
    let launchers = outs
        .iter()
        .filter(|v| v["daemon"]["bootstrapped"] == true)
        .count();
    assert_eq!(launchers, 1, "exactly one client may launch tammad");
    assert!(home.path().join("bootstrap.lock").exists());

    // `daemon status` reports protocol/version compatibility and advertised features.
    let v = ok(&tamma(home.path(), &["daemon", "status", "--json"]));
    assert_eq!(v["compatibility"]["protocol_compatible"], true);
    assert_eq!(v["compatibility"]["version_match"], true);
    let features = v["daemon"]["features"].as_array().unwrap();
    assert!(features.iter().any(|f| f == "lawh"), "{features:?}");

    // `daemon restart` drains and relaunches through the same single-launcher path.
    let old = *pids.iter().next().unwrap();
    let v = ok(&tamma(home.path(), &["daemon", "restart", "--json"]));
    assert_eq!(v["command"], "daemon.restart");
    assert_eq!(v["previous_pid"], old);
    assert_ne!(v["pid"].as_u64().unwrap(), old);

    // `daemon logs` reads the redacted structured log even without a live connection.
    let v = ok(&tamma(
        home.path(),
        &["daemon", "logs", "-n", "5", "--json"],
    ));
    assert_eq!(v["command"], "daemon.logs");
    assert!(v["count"].as_u64().unwrap() <= 5);
}

/// D1-2: closing a client (even abruptly) never stops the daemon or a workflow.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn detach_without_stop() {
    let home = Home::new();
    let daemon = home.start().await;
    seed(&mut client(&daemon).await).await;

    let mut child = tamma_cmd(home.path(), &["logs", "--follow", "--json", "--tail", "2"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let first = tokio::task::spawn_blocking(move || {
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        line
    })
    .await
    .unwrap();
    let v: Value = serde_json::from_str(first.trim()).unwrap();
    assert_eq!(v["event"], "daemon.event");
    child.kill().unwrap();
    let _ = child.wait();

    let v = ok(&tamma_async(home.path(), &["status", "--workflow", "wf-1", "--json"]).await);
    assert_eq!(v["workflow"]["status"], "running");
    assert_eq!(v["daemon"]["running"], true);
    daemon.shutdown().await;
}

/// D1-2 / D1-4 `--json` contracts and deterministic exit codes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scripting_json_contracts_and_exit_codes() {
    let home = Home::new();
    let daemon = home.start().await;
    seed(&mut client(&daemon).await).await;
    let p = home.path();

    // logs: bounded, filtered, read-only.
    let v = ok(&tamma_async(
        p,
        &["logs", "--workflow", "wf-1", "--json", "--tail", "100"],
    )
    .await);
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["count"], 5, "start + approval + 3 steps");

    // inbox: ten canonical pills; `approved` lands in the `accepted` pill.
    let v = ok(&tamma_async(p, &["inbox", "--state", "accepted", "--json"]).await);
    assert_eq!(v["pills"].as_array().unwrap().len(), 10);
    assert_eq!(v["count"], 1);
    assert_eq!(v["items"][0]["id"], "ap-0");
    assert_eq!(v["items"][0]["pill"], "accepted");
    let v = ok(&tamma_async(p, &["inbox", "--json"]).await);
    assert_eq!(v["pending"], 1);
    assert_eq!(v["items"][0]["pill"], "pending");
    let out = tamma_async(p, &["inbox", "respond", "t-missing", "--option", "accept"]).await;
    assert_eq!(code(&out), 9, "only Tamma Desktop can respond to tasks");
    let out = tamma_async(p, &["inbox", "respond", "t-1", "--option", "revise"]).await;
    assert_eq!(code(&out), 2, "revise without feedback is a usage error");

    // config: resolve / layers / validate through the daemon's layered catalog.
    let v = ok(&tamma_async(p, &["config", "resolve", "--json"]).await);
    assert_eq!(v["command"], "config.resolve");
    let v = ok(&tamma_async(p, &["config", "layers", "--json"]).await);
    assert_eq!(v["command"], "config.layers");
    let v = ok(&tamma_async(p, &["config", "validate", "--json"]).await);
    assert_eq!(v["valid"], true);

    // threads / run / stop / import degraded paths.
    let out = tamma_async(p, &["threads", "tree", "th-missing", "--json"]).await;
    assert_eq!(code(&out), 6);
    assert_eq!(stdout_json(&out)["error"]["category"], "not_found");
    let out = tamma_async(p, &["run", "-d", "no-such-definition", "--json"]).await;
    assert_eq!(code(&out), 2);
    let out = tamma_async(p, &["stop", "wf-1", "--json"]).await;
    assert_eq!(code(&out), 2, "stop --json requires --yes");
    let out = tamma_async(p, &["stop", "wf-1"]).await;
    assert_eq!(code(&out), 2, "non-interactive stop requires --yes");
    let out = tamma_async(p, &["import", "/definitely/not/here.tar", "--dry-run"]).await;
    assert_eq!(code(&out), 6);

    // accounts / quotas / cost: honest, never invented.
    let v = ok(&tamma_async(p, &["quotas", "--json"]).await);
    assert_eq!(v["command"], "quotas");
    let v = ok(&tamma_async(p, &["cost", "--json"]).await);
    assert_eq!(v["buckets"], json!(["actual", "estimated", "imputed"]));

    // pair / devices: starting and approving pairing require Tamma Desktop; the phone completes
    // its Noise IK provisional handshake over the LAN WebSocket gateway (`op = 2`), while the CLI
    // lists pending requests/devices and revokes access.
    let v = ok(&tamma_async(p, &["devices", "list", "--json"]).await);
    assert_eq!(
        (v["count"].as_u64(), v["pending"].as_array().map(Vec::len)),
        (Some(0), Some(0))
    );
    let out = tamma_async(p, &["pair", "--json"]).await;
    assert_eq!(code(&out), 9, "only Tamma Desktop can start device pairing");
    let mut c = client(&daemon).await;
    c.call(
        "remote.config.set",
        json!({"lan": {"enabled": true, "bind": "127.0.0.1", "port": 0}}),
    )
    .await
    .unwrap();
    let lan_url = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let st = c.call("remote.status", json!({})).await.unwrap();
            if let Some(addr) = st["routes"]
                .as_array()
                .and_then(|arr| arr.iter().find(|r| r["kind"] == "lan"))
                .and_then(|r| r["address"].as_str())
                .filter(|a| a.starts_with("ws://127.0.0.1:"))
            {
                break addr.to_owned();
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("LAN gateway did not publish a route");
    let started = c.call("device.pair.start", json!({})).await.unwrap();
    let qr = PairingQr::parse(started["uri"].as_str().unwrap(), now_ms()).unwrap();
    let bundle: HostKeyBundle = serde_json::from_value(started["bundle"].clone()).unwrap();
    let phone = DeviceKeys::generate();
    let pairing = PairingClient::new(&phone, qr, &bundle, "CLI Phone", "android").unwrap();
    let (m1, _init) = pairing.request(now_ms()).unwrap();
    {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let (mut ws, _) = tokio_tungstenite::connect_async(&lan_url).await.unwrap();
        let mut pkt = Vec::with_capacity(1 + m1.len());
        pkt.push(2);
        pkt.extend_from_slice(&m1);
        ws.send(Message::binary(pkt)).await.unwrap();
        let reply = ws.next().await.unwrap().unwrap().into_data();
        assert_eq!(reply.first(), Some(&2));
        let _ = ws.close(None).await;
    }
    let v = ok(&tamma_async(p, &["devices", "list", "--json"]).await);
    let pending = &v["pending"][0];
    assert_eq!(pending["deviceId"], json!(phone.device_id));
    assert_eq!(
        pending["sas"],
        json!(pairing.sas()),
        "desktop and phone codes match"
    );
    let request = pending["requestId"].as_str().unwrap().to_owned();
    let out = tamma_async(p, &["devices", "approve", "req-unknown", "--json"]).await;
    assert_eq!(
        code(&out),
        9,
        "only Tamma Desktop can approve device pairing"
    );
    let phone_code = pairing.sas();
    let v = c
        .call(
            "device.pair.approve",
            json!({"requestId": request, "sas": phone_code}),
        )
        .await
        .unwrap();
    assert_eq!(v["deviceId"], json!(phone.device_id));
    let v = ok(&tamma_async(p, &["devices", "list", "--json"]).await);
    assert_eq!(v["count"], 1);
    assert_eq!(v["devices"][0]["status"], "active");
    let v = ok(&tamma_async(p, &["devices", "revoke", "--json", "--", &phone.device_id]).await);
    assert_eq!(v["state"], "revoked");
    let v = ok(&tamma_async(p, &["devices", "list", "--json"]).await);
    assert_eq!(v["devices"][0]["status"], "revoked");
    drop(c);

    let comments = tamma_async(p, &["lawh", "comments", "missing-page", "--json"]).await;
    assert_eq!(code(&comments), 6);
    assert_eq!(stdout_json(&comments)["error"]["category"], "not_found");

    // lawh: thin wrappers over the merged lawh.* RPCs.
    let v = ok(&tamma_async(p, &["lawh", "pages", "--json"]).await);
    assert_eq!(v["count"], 0);
    let v = ok(&tamma_async(p, &["lawh", "decisions", "--json"]).await);
    assert_eq!(v["count"], 0);
    let out = tamma_async(
        p,
        &["lawh", "answer", "dc-missing", "--option", "a", "--json"],
    )
    .await;
    assert_eq!(code(&out), 9, "only Tamma Desktop can answer decisions");

    daemon.shutdown().await;
}

/// D1-5: CLI → Desktop handoff carries the exact cursor without creating anything, and the
/// reverse `attach` resumes the same stream after that cursor.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bidirectional_handoff_continuity() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    seed(&mut c).await;
    let p = home.path();

    let before = ok(&tamma_async(p, &["threads", "--json"]).await)["count"].clone();
    let v = ok(&tamma_async(p, &["handoff", "desktop", "wf-1", "--no-launch", "--json"]).await);
    let cursor: u64 = v["cursor"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        v["route"],
        format!("tamma://workflow/wf-1?cursor={cursor}&tab=thread")
    );
    assert_eq!(v["created"], false);
    assert_eq!(v["launched"], false);
    assert_eq!(v["pendingDecisions"], json!(["ap-1"]));
    // The cursor is the last event of wf-1 (the seed ends with three wf-1 steps).
    let head: u64 = v["head"].as_str().unwrap().parse().unwrap();
    assert_eq!(cursor, head);

    // Work keeps flowing while the "other surface" takes over.
    submit(
        &mut c,
        "WORKFLOW.STEP.COMPLETED",
        json!({"workflow_id": "wf-1", "status": "running", "message": "step after handoff"}),
        json!([{"key": "workflowId", "value": "wf-1"}]),
    )
    .await;

    let v = ok(&tamma_async(
        p,
        &[
            "attach",
            "wf-1",
            "--cursor",
            &cursor.to_string(),
            "--no-tui",
            "--json",
        ],
    )
    .await);
    assert_eq!(v["attached"], true);
    assert_eq!(v["cursor"], cursor.to_string());
    let new_head: u64 = v["head"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        new_head,
        cursor + 1,
        "exactly the post-handoff event remains to render"
    );
    assert_eq!(v["pendingDecisions"], json!(["ap-1"]));
    assert_eq!(v["created"], false);

    // Same pending decision, same workflow count: nothing was forked or duplicated.
    let after = ok(&tamma_async(p, &["threads", "--json"]).await)["count"].clone();
    assert_eq!(before, after);
    let v = ok(&tamma_async(p, &["inbox", "--json"]).await);
    assert_eq!(v["pending"], 1);

    // Tabs and ids are validated against Desktop's closed grammar.
    let v = ok(&tamma_async(
        p,
        &[
            "handoff",
            "desktop",
            "wf-1",
            "--tab",
            "diff",
            "--cursor",
            "1",
            "--no-launch",
            "--json",
        ],
    )
    .await);
    assert_eq!(v["route"], "tamma://workflow/wf-1?cursor=1&tab=diff");
    let out = tamma_async(p, &["handoff", "desktop", "wf-unknown", "--no-launch"]).await;
    assert_eq!(code(&out), 6);
    let out = tamma_async(p, &["handoff", "desktop", "a/../b", "--no-launch"]).await;
    assert_eq!(code(&out), 2);
    let out = tamma_async(p, &["attach", "wf-1", "--cursor", "999999", "--no-tui"]).await;
    assert_eq!(code(&out), 2, "a cursor beyond the head is rejected");

    // PTY lease handoff against an unknown terminal fails honestly and leaves no lease.
    let out = tamma_async(
        p,
        &[
            "attach",
            "wf-1",
            "--pty",
            "term-missing",
            "--no-tui",
            "--json",
        ],
    )
    .await;
    assert_ne!(code(&out), 0);
    assert_eq!(stdout_json(&out)["ok"], false);

    daemon.shutdown().await;
}
