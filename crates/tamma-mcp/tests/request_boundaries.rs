//! Exercise the server at the line-delimited protocol and control-plane boundaries.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use serde_json::{json, Value};
use std::io::{BufReader, Cursor};
use tamma_mcp::{ControlPlane, McpServer, ToolPolicy};

#[derive(Default)]
struct Observer {
    deadlines: Vec<u64>,
}

impl ControlPlane for Observer {
    fn call(&mut self, _: &str, _: Value) -> Result<Value, String> {
        Ok(json!({"ok":true}))
    }
    fn call_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: u64,
    ) -> Result<Value, String> {
        self.deadlines.push(timeout);
        Ok(json!({"accepted_options":params["options"],"method":method}))
    }
}

fn invoke(server: &mut McpServer<Observer>, name: &str, args: Value) -> Value {
    server
        .handle(json!({"id":42,"method":"tools/call","params":{"name":name,"arguments":args}}))
        .unwrap()["result"]
        .clone()
}

#[test]
fn question_choices_have_bounded_wording_and_only_valid_choices_reach_the_plane() {
    let mut s = McpServer::with_token(
        Observer::default(),
        ToolPolicy::agent(),
        Some("fixture".into()),
    );
    for (choices, accepted) in [
        (json!([]), true),
        (json!(vec!["yes"; 8]), true),
        (json!(vec!["yes"; 9]), false),
        (json!(["a".repeat(500)]), true),
        (json!(["a".repeat(501)]), false),
        (json!([" "]), false),
        (json!([1]), false),
        (json!([{}]), false),
        (
            json!([{"label":"Yes","action_key":"x".repeat(160),"recommended":true}]),
            true,
        ),
        (json!([{"text":"Go","action_key":"x".repeat(161)}]), false),
        (json!([{"text":false}]), false),
        (json!([{"label":" "}]), false),
        (json!([{"label":"Yes","unexpected":true}]), false),
        (json!([{"label":"Yes","recommended":"yes"}]), false),
    ] {
        let r = invoke(
            &mut s,
            "tamma_ask_orchestrator",
            json!({"question":"Which?","options":choices}),
        );
        assert_eq!(r["isError"], !accepted);
        if accepted {
            let observed: Value =
                serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
            assert!(observed["accepted_options"] == choices);
        }
    }
    assert_eq!(s.into_plane().deadlines, vec![120_000; 4]);
}

#[test]
fn timed_tools_set_the_control_plane_deadline_from_the_operation() {
    let mut s = McpServer::with_token(
        Observer::default(),
        ToolPolicy::agent(),
        Some("fixture".into()),
    );
    let mut expected_deadlines = Vec::new();
    for (name, args, expected) in [
        ("tamma_thread_wait", json!({"thread_id":"t"}), 130000),
        (
            "tamma_thread_wait",
            json!({"thread_id":"t","timeout_ms":5000}),
            15000,
        ),
        (
            "tamma_ask_orchestrator_reply",
            json!({"request_id":"r"}),
            30000,
        ),
        (
            "tamma_ask_orchestrator_reply",
            json!({"request_id":"r","timeout_ms":0}),
            30000,
        ),
        (
            "tamma_ask_orchestrator_reply",
            json!({"request_id":"r","timeout_ms":5000}),
            15000,
        ),
        ("tamma_providers_models", json!({"refresh":false}), 30000),
        ("tamma_providers_models", json!({"refresh":true}), 120000),
        // A card waits for the person: no deadline but the one the agent names.
        (
            "tamma_request_secret",
            json!({"label":"l","reason":"r"}),
            tamma_mcp::MCP_CALL_TIMEOUT_MS,
        ),
        (
            "tamma_store_secret",
            json!({"secret_ref":"secret-ref:x","target":"keychain","name":"N"}),
            tamma_mcp::MCP_CALL_TIMEOUT_MS,
        ),
        (
            "tamma_request_secret",
            json!({"label":"l","reason":"r","timeout_ms":5000}),
            15000,
        ),
    ] {
        assert_eq!(
            invoke(&mut s, name, args)["isError"],
            false,
            "{name} expected {expected}ms"
        );
        expected_deadlines.push(expected);
    }
    assert_eq!(s.into_plane().deadlines, expected_deadlines);
}

#[test]
fn malformed_agent_configuration_reports_io_errors_and_valid_configuration_serves_requests() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cfg");
    let load =
        || McpServer::from_agent_config_file(Observer::default(), ToolPolicy::agent(), &path);
    assert_eq!(load().err().unwrap().kind(), std::io::ErrorKind::NotFound);
    std::fs::write(&path, b"{").unwrap();
    assert_eq!(
        load().err().unwrap().kind(),
        std::io::ErrorKind::InvalidData
    );
    std::fs::write(&path, b"{}").unwrap();
    let mut s = load().unwrap();
    assert!(!s.initialized());
    let mut bytes = vec![b'x'; 1024 * 1024 + 25];
    bytes.extend_from_slice(b"\n{\"id\":7,\"method\":\"initialize\",\"params\":{}}\n");
    let mut output = Vec::new();
    s.serve(
        BufReader::with_capacity(31, Cursor::new(bytes)),
        &mut output,
    )
    .unwrap();
    let replies: Vec<Value> = output
        .split(|b| *b == b'\n')
        .filter(|b| !b.is_empty())
        .map(|b| serde_json::from_slice(b).unwrap())
        .collect();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["error"]["code"], -32600);
    assert_eq!(replies[1]["id"], 7);
    assert!(!s.initialized());
    assert!(s
        .handle(json!({"method":"notifications/initialized"}))
        .is_none());
    assert!(s.initialized());
}

#[test]
fn direct_control_plane_reports_absent_and_stale_daemon_metadata() {
    use tamma_mcp::DaemonControlPlane;
    use tammad::lock::{InstanceLock, PidInfo};
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(dir.path()).unwrap();
    let mut plane = DaemonControlPlane::new(root.clone()).unwrap();
    let absent = plane.call("daemon.status", json!({})).err().unwrap();
    assert!(absent.contains("not running"));
    let mut lock = InstanceLock::acquire(&root).unwrap();
    lock.publish(&PidInfo {
        pid: std::process::id(),
        version: "1".into(),
        protocol: tamma_core::PROTOCOL_VERSION,
        endpoint: root.socket_path(),
        store_id: "fixture".into(),
        started_at: "fixture".into(),
    })
    .unwrap();
    let stale = plane.call("daemon.status", json!({})).err().unwrap();
    assert!(stale.contains("cannot reach"));
}

#[test]
fn missing_request_method_returns_an_error_only_for_calls_with_an_id() {
    let mut s = McpServer::with_token(Observer::default(), ToolPolicy::default(), None);
    let r = s.handle(json!({"id":7})).unwrap();
    assert_eq!(r["id"].as_u64(), Some(7));
    assert_eq!(r["error"]["code"].as_i64(), Some(-32600));
    assert!(s.handle(json!({})).is_none());
}

#[test]
fn startup_reads_its_configuration_before_building_the_advertised_catalog() {
    const CHILD: &str = "TAMMA_CONFIG_CATALOG_PROBE";
    if std::env::var_os(CHILD).is_some() {
        let mut server = McpServer::new(Observer::default(), ToolPolicy::agent());
        let result = server
            .handle(json!({"id":1,"method":"tools/list"}))
            .unwrap();
        assert!(result["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "tamma_provider_status"));
        assert!(result["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["name"] != "tamma_thread_read"));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.json");
    std::fs::write(
        &path,
        serde_json::to_vec(
            &json!({"mcpServers":{"tamma":{"env":{(tamma_core::AGENT_SESSION_ENV):"1"}}}}),
        )
        .unwrap(),
    )
    .unwrap();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "startup_reads_its_configuration_before_building_the_advertised_catalog",
        ])
        .env(CHILD, "1")
        .env("TAMMA_AGENT_CONFIG", path)
        .env_remove("TAMMA_AGENT_TOKEN")
        .env_remove(tamma_core::AGENT_SESSION_ENV)
        .output()
        .unwrap();
    assert!(child.status.success());
}

#[test]
fn a_daemon_that_accepts_a_call_but_never_answers_returns_a_timeout() {
    use tamma_core::{Capabilities, StateRoot, PROTOCOL_VERSION};
    use tammad::{
        ipc::{codec::encode_json, transport::Listener},
        lock::{InstanceLock, PidInfo},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let server_root = root.clone();
    let (ready, started) = std::sync::mpsc::sync_channel(1);
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut lock = InstanceLock::acquire(&server_root).unwrap();
            let mut listener = Listener::bind(&server_root).unwrap();
            lock.publish(&PidInfo {
                pid: std::process::id(),
                version: "1".into(),
                protocol: PROTOCOL_VERSION,
                endpoint: listener.endpoint().into(),
                store_id: "fixture".into(),
                started_at: "fixture".into(),
            }).unwrap();
            ready.send(()).unwrap();
            let (mut stream, _) = listener.accept().await.unwrap();
            let size = stream.read_u32().await.unwrap() as usize;
            assert!((2..65536).contains(&size));
            let mut buf = vec![0; size];
            stream.read_exact(&mut buf).await.unwrap();
            let request: Value = serde_json::from_slice(&buf[1..]).unwrap();
            let ack = json!({
                "protocol": PROTOCOL_VERSION, "server": {"name":"fixture", "version":"1"},
                "encoding": "json", "capabilities": Capabilities::server(), "store_id": "fixture", "head": "0"
            });
            let reply = json!({"jsonrpc":"2.0", "id":request["id"], "result":ack});
            let frame = encode_json(&serde_json::to_vec(&reply).unwrap()).unwrap();
            stream.write_all(&frame).await.unwrap();
            // The connection closes when the caller times out.
            let mut call = Vec::new();
            stream.read_to_end(&mut call).await.unwrap();
            let received: Value = serde_json::from_slice(&call[5..]).unwrap();
            assert!(received["method"] == "daemon.status");
            listener.cleanup();
        });
    });
    started
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    let mut plane = tamma_mcp::DaemonControlPlane::new(root).unwrap();
    let err = plane
        .call_with_timeout("daemon.status", json!({}), 100)
        .err()
        .unwrap();
    assert!(err.contains("timed out"));
    // The timed-out connection is dropped with the call. On Windows its named pipe closes only
    // once the plane's runtime runs again (its pending read is cancelled there): the plane goes
    // first, so the daemon sees the end.
    drop(plane);
    server.join().unwrap();
}
