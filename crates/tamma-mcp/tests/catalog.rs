//! Exercise the wire contract that a client discovers through tools/list.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]

use serde_json::{json, Value};
use tamma_mcp::{ControlPlane, McpServer, ToolPolicy};

struct EchoRoute;

impl ControlPlane for EchoRoute {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        Ok(json!({"method":method,"params":params}))
    }
}

fn call(server: &mut McpServer<EchoRoute>, name: &str, arguments: Value) -> Value {
    server
        .handle(json!({"id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}))
        .unwrap()["result"]
        .clone()
}

fn route(name: &str) -> &'static str {
    match name {
        "tamma_thread_messages" => "thread.messages",
        "tamma_thread_send" => "thread.send",
        "tamma_thread_wait" => "thread.wait",
        "tamma_workflow_status" => "workflow.status",
        "tamma_thread_list" => "thread.list",
        "tamma_thread_read" => "thread.get",
        "tamma_document_list" => "document.list",
        "tamma_provider_status" => "provider.account.status",
        "tamma_connector_list" => "connector.account.list",
        "tamma_issue_read" => "orc.tool.issue.read",
        "tamma_issue_update" => "orc.tool.issue.update",
        "tamma_watch_file" => "orc.tool.watch.file",
        "tamma_watch_alert" => "orc.tool.watch.alert",
        "tamma_wake_schedule" => "orc.tool.wake.schedule",
        "tamma_watch_list" => "orc.tool.watch.list",
        "tamma_providers_limits" => "orc.tool.providers.limits",
        "tamma_providers_models" => "orc.tool.providers.models",
        "tamma_git_commit" => "orc.tool.git.commit",
        "tamma_git_push" => "orc.tool.git.push",
        "tamma_watch_cancel" => "orc.tool.watch.cancel",
        "tamma_chat_history" => "orc.tool.chat.history",
        "tamma_thread_history" => "orc.tool.thread.history",
        "tamma_ask_orchestrator" => "orc.tool.orc.ask",
        "tamma_ask_orchestrator_reply" => "orc.tool.orc.ask.reply",
        "tamma_juice_get_account" => "orc.tool.juice.get_account",
        "tamma_juice_list_models" => "orc.tool.juice.list_models",
        "tamma_juice_list_generations" => "orc.tool.juice.list_generations",
        "tamma_juice_get_generation" => "orc.tool.juice.get_generation",
        "tamma_juice_wait_for_generation" => "orc.tool.juice.wait_for_generation",
        "tamma_juice_get_generation_html" => "orc.tool.juice.get_generation_html",
        "tamma_juice_get_generation_download_url" => "orc.tool.juice.get_generation_download_url",
        "tamma_juice_get_generation_share" => "orc.tool.juice.get_generation_share",
        "tamma_juice_create_generation" => "orc.tool.juice.create_generation",
        "tamma_juice_cancel_generation" => "orc.tool.juice.cancel_generation",
        "tamma_juice_share_generation" => "orc.tool.juice.share_generation",
        "tamma_juice_unshare_generation" => "orc.tool.juice.unshare_generation",
        "tamma_juice_delete_generation" => "orc.tool.juice.delete_generation",
        "tamma_mcp_list_servers" => "mcp.list_servers",
        "tamma_mcp_list_tools" => "mcp.list_tools",
        "tamma_mcp_call" => "mcp.call",
        "tamma_request_secret" => "orc.agent.secret.request",
        "tamma_store_secret" => "orc.agent.secret.store_to",
        _ => panic!("new tool {name} needs a routing expectation"),
    }
}

#[test]
fn every_advertised_tool_routes_its_arguments_and_rejects_invalid_inputs() {
    let mut server = McpServer::with_token(EchoRoute, ToolPolicy::agent(), Some("fixture".into()));
    let list = server
        .handle(json!({"id":1,"method":"tools/list"}))
        .unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 42);
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        // Only the Juice tools and a call to an added MCP server may leave this computer, and
        // only one of them deletes for good.
        let hints = &tool["annotations"];
        assert_eq!(
            hints["openWorldHint"],
            name.starts_with("tamma_juice_") || name == "tamma_mcp_call",
            "{name}"
        );
        assert_eq!(
            hints["destructiveHint"],
            name == "tamma_juice_delete_generation",
            "{name}"
        );
        let schema = &tool["inputSchema"];
        let props = schema["properties"].as_object().unwrap();
        let mut args = json!({});
        for (key, spec) in props {
            args[key] = match spec["type"].as_str().unwrap() {
                "string" if spec["enum"].is_array() => spec["enum"][0].clone(),
                // A single-use secret handle, the only form the reply keeps unredacted.
                "string" if key == "secret_ref" => json!(format!("secret-ref:{}", "a".repeat(32))),
                "string" => json!(format!("fixture-{key}")),
                "boolean" => json!(false),
                "integer" => spec["maximum"].clone(),
                "array" if spec["items"]["type"] == "string" => json!(["src/lib.rs"]),
                "array" => json!([{"text":"Proceed","recommended":true}]),
                "object" => json!({"text": "fixture"}),
                other => panic!("unhandled schema type {other}"),
            };
        }
        let response = call(&mut server, name, args.clone());
        assert_eq!(response["isError"], false, "{name}: {response}");
        let received: Value =
            serde_json::from_str(response["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(received["method"], route(name));
        for (key, expected) in args.as_object().unwrap() {
            if name == "tamma_workflow_status" && key != "workflow_id" {
                assert!(received["params"].get(key).is_none());
            } else {
                assert_eq!(&received["params"][key], expected, "{name}.{key}");
            }
            let mut invalid = args.clone();
            invalid[key] = Value::Null;
            assert_eq!(
                call(&mut server, name, invalid)["isError"],
                true,
                "{name}.{key}"
            );
        }
        for key in schema["required"].as_array().unwrap() {
            let mut missing = args.clone();
            missing
                .as_object_mut()
                .unwrap()
                .remove(key.as_str().unwrap());
            assert_eq!(
                call(&mut server, name, missing)["isError"],
                true,
                "{name}.{key}"
            );
        }
        args["unknown"] = json!(1);
        assert_eq!(call(&mut server, name, args)["isError"], true, "{name}");
    }
}

#[test]
fn sibling_cli_is_found_only_when_installed_beside_the_server() {
    const CHILD: &str = "TAMMA_TEST_SIBLING_PROBE";
    if let Some(dir) = std::env::var_os(CHILD) {
        let path =
            std::path::PathBuf::from(dir).join(format!("tamma{}", std::env::consts::EXE_SUFFIX));
        assert!(tamma_mcp::sibling_tamma_exe().is_none());
        std::fs::write(&path, []).unwrap();
        assert_eq!(
            tamma_mcp::sibling_tamma_exe()
                .unwrap()
                .canonicalize()
                .unwrap(),
            path.canonicalize().unwrap()
        );
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let probe = dir
        .path()
        .join(format!("probe{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(std::env::current_exe().unwrap(), &probe).unwrap();
    let result = std::process::Command::new(probe)
        .env(CHILD, dir.path())
        .args([
            "--exact",
            "sibling_cli_is_found_only_when_installed_beside_the_server",
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
}
