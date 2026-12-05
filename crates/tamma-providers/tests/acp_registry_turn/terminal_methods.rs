use super::*;

#[test]
fn advertised_terminal_method_controls_the_prepared_login() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().canonicalize().unwrap();
    let program = folder.join("cline");
    std::fs::write(
        &program,
        r#"#!/usr/bin/env python3
import json
from pathlib import Path
import sys
assert sys.argv[1:] == ["--acp"]
for line in sys.stdin:
    msg = json.loads(line)
    if msg.get("method") == "initialize":
        methods = json.loads(Path(__file__).with_name("methods.json").read_text())
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {
            "protocolVersion": 1, "agentCapabilities": {}, "authMethods": methods
        }}), flush=True)
"#,
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut cfg = HubConfig::new(folder.join("state/providers"));
    cfg.ambient = AmbientEnv::Fixed(vec![
        ("HOME".into(), folder.join("home").display().to_string()),
        ("PATH".into(), format!("{}:/usr/bin:/bin", folder.display())),
    ]);
    cfg.factory = tamma_providers::drivers::ScriptedFactory::new();
    let hub = Arc::new(
        ProviderHub::open(
            cfg,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(
        serde_json::from_value(json!({
            "instance_id":"test-cline","driver":"acpRegistry:cline","config":{"binary":program}
        }))
        .unwrap(),
    )
    .unwrap();
    for (methods, output) in [
        (json!([{"type":"user"}]), Ok(None)),
        (json!([{"type":"terminal"}]), Ok(Some(vec!["--acp"]))),
        (
            json!([{"type":"user"},{"type":"terminal","args":["login","--device"],"env":{}}]),
            Ok(Some(vec!["--acp", "login", "--device"])),
        ),
        (
            json!([{"type":"terminal","args":42}]),
            Err("Invalid terminal sign-in arguments"),
        ),
        (
            json!([{"type":"terminal","args":["two words"]}]),
            Err("Unsupported terminal sign-in arguments"),
        ),
        (
            json!([{"type":"terminal","env":false}]),
            Err("Invalid terminal sign-in environment"),
        ),
        (
            json!([{"type":"terminal","env":{"SAMPLE":"test"}}]),
            Err("Unsupported terminal sign-in environment"),
        ),
    ] {
        std::fs::write(folder.join("methods.json"), methods.to_string()).unwrap();
        let result = hub.prepare_login_terminal("test-cline");
        match output {
            Ok(None) => assert!(result.unwrap().is_none()),
            Ok(Some(args)) => {
                let launch = result.unwrap().unwrap();
                assert_eq!(launch.instance_id, "test-cline");
                assert_eq!(launch.argv[0], program.to_str().unwrap());
                assert_eq!(launch.argv[1..], args);
            }
            Err(detail) => assert!(result.unwrap_err().message.contains(detail), "{methods}"),
        }
    }
}
