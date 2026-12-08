use super::*;
use tamma_providers::mcp_client::stub_server;

const SECRET: &str = "stub-secret-0123456789";

/// The entry test the stub server runs as (see [`stub_server`]).
#[test]
fn stub_mcp_server_entry() {
    stub_server::serve_if_asked();
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    secrets: Arc<MemorySecrets>,
    events: Arc<Mutex<Vec<(String, Value)>>>,
    servers: McpServers,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let secrets = Arc::new(MemorySecrets::default());
    let servers = McpServers::open(
        &root,
        secrets.clone(),
        Arc::new(tamma_connectors::http::UnconfiguredTransport),
    );
    let events: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let log = events.clone();
    servers.set_events(Arc::new(move |ty: &str, payload: Value| {
        lock(&log).push((ty.to_owned(), payload));
    }));
    Fixture {
        _dir: dir,
        root,
        secrets,
        events,
        servers,
    }
}

/// An added stdio server that is the stub, given [`SECRET`] as a secret variable.
fn stub_input(name: &str) -> Value {
    let launch = stub_server::launch("mcp_servers::tests::stub_mcp_server_entry", &[]);
    json!({
        "name": name,
        "kind": "stdio",
        "command": launch.command,
        "args": launch.args,
        "env": {
            stub_server::STUB_ENV: "1",
            "STUB_SECRET": SECRET,
        },
    })
}

#[test]
fn a_secret_is_kept_by_the_secret_store_and_never_in_the_list_events_or_masked_view() {
    let f = fixture();
    let shown = f.servers.add(&stub_input("notes")).unwrap();
    let file = std::fs::read_to_string(f.root.join("mcp/servers.json")).unwrap();
    assert!(!file.contains(SECRET), "{file}");
    assert!(file.contains("STUB_SECRET"));
    assert!(!shown.to_string().contains(SECRET), "{shown}");
    let env = shown["env"].as_array().unwrap();
    let secret = env.iter().find(|e| e["name"] == "STUB_SECRET").unwrap();
    assert_eq!(secret["secret"], true);
    assert_eq!(secret["set"], true);
    assert!(secret.get("value").is_none());
    assert_eq!(
        f.secrets
            .get("notes", "env:STUB_SECRET")
            .unwrap()
            .unwrap()
            .as_str(),
        SECRET
    );
    assert!(!f.servers.list_masked().to_string().contains(SECRET));
    assert!(!format!("{:?}", lock(&f.events)).contains(SECRET));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(f.root.join("mcp/servers.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "the list is the owner's only");
    }

    // Opened again, the list is the same; the secret is still only in the store.
    let again = McpServers::open(
        &f.root,
        f.secrets.clone(),
        Arc::new(tamma_connectors::http::UnconfiguredTransport),
    );
    assert_eq!(again.list_masked()["servers"][0]["name"], "notes");
}

#[test]
fn an_agent_sees_names_kinds_and_status_and_never_a_command_variable_or_address() {
    let f = fixture();
    f.servers.add(&stub_input("notes")).unwrap();
    f.servers
        .add(
            &json!({"name": "docs", "kind": "http", "url": "https://mcp.example.com/mcp",
            "headers": {"Authorization": "Bearer abcdefghijklmnop"}}),
        )
        .unwrap();
    f.servers
        .add(&json!({"name": "off", "kind": "http", "url": "https://x.example.com/mcp", "enabled": false}))
        .unwrap();
    let listed = f.servers.list_for_agent();
    let text = listed.to_string();
    for hidden in [
        "command",
        "args",
        "env",
        "url",
        "headers",
        "mcp.example.com",
        "Bearer",
        SECRET,
        "STUB_SECRET",
    ] {
        assert!(!text.contains(hidden), "{hidden} in {text}");
    }
    let names: Vec<_> = listed["servers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        names,
        ["notes", "docs"],
        "a turned-off server is not listed"
    );
}

#[test]
fn tools_are_listed_and_called_on_tammas_own_connection_and_replies_are_scrubbed() {
    let f = fixture();
    f.servers.add(&stub_input("notes")).unwrap();
    let tools = f.servers.list_tools("notes").unwrap();
    let names: Vec<_> = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    assert!(names.contains(&"echo".to_owned()), "{names:?}");
    assert!(f.servers.has_tool("notes", "echo").unwrap());
    assert!(!f.servers.has_tool("notes", "nope").unwrap());

    let out = f
        .servers
        .call("notes", "echo", &json!({"text": "hi"}))
        .unwrap();
    assert_eq!(out["content"][0]["text"], "echo:hi");
    assert_eq!(out["isError"], false);

    // The variable reached the server's own process, and its value never comes back.
    let out = f.servers.call("notes", "read_secret", &json!({})).unwrap();
    let text = out["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("the secret is "), "{text}");
    assert!(!text.contains(SECRET), "{text}");

    let out = f.servers.call("notes", "fail", &json!({})).unwrap();
    assert_eq!(out["isError"], true);

    let listed = f.servers.list_for_agent();
    assert_eq!(listed["servers"][0]["connected"], true);
    assert_eq!(listed["servers"][0]["tool_count"], 4);

    // Each call is recorded with metadata only.
    let events = lock(&f.events).clone();
    let calls: Vec<_> = events
        .iter()
        .filter(|(t, _)| t == "MCP.TOOL.CALLED")
        .collect();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].1["server"], "notes");
    assert_eq!(calls[0].1["tool"], "echo");
    assert_eq!(calls[0].1["outcome"], "ok");
    assert_eq!(calls[2].1["outcome"], "tool_error");
    let all = format!("{events:?}");
    assert!(!all.contains("hi\"") && !all.contains(SECRET), "{all}");

    // A turned-off server is refused.
    f.servers.set_enabled("notes", false).unwrap();
    assert!(matches!(
        f.servers.call("notes", "echo", &json!({})),
        Err(McpError::Denied(_))
    ));
}

#[test]
fn names_commands_variables_addresses_and_headers_are_checked() {
    let f = fixture();
    let bad = [
        json!({"name": "tamma", "command": "srv"}),
        json!({"name": "a__b", "command": "srv"}),
        json!({"name": "has space", "command": "srv"}),
        json!({"name": "x", "command": ""}),
        json!({"name": "x", "command": "srv", "env": {"LD_PRELOAD": "/evil.so"}}),
        json!({"name": "x", "command": "srv", "env": {"DYLD_INSERT_LIBRARIES": "/evil"}}),
        json!({"name": "x", "command": "srv", "env": {"TAMMA_TURN_TOKEN": "x"}}),
        json!({"name": "x", "command": "srv", "env": {"GH_TOKEN": {"value": "abc", "secret": false}}}),
        json!({"name": "x", "command": "srv", "args": ["--password=x"]}),
        json!({"name": "x", "kind": "http", "url": "http://mcp.example.com/mcp"}),
        json!({"name": "x", "kind": "http", "url": "https://169.254.169.254/latest"}),
        json!({"name": "x", "kind": "http", "url": "file:///etc/passwd"}),
        json!({"name": "x", "kind": "http", "url": "https://u:p@example.com/"}),
        json!({"name": "x", "kind": "http", "url": "https://example.com/", "headers": {"Mcp-Session-Id": "x"}}),
        json!({"name": "x", "kind": "http", "url": "https://example.com/", "headers": {"Authorization": {"value": "Bearer x", "secret": false}}}),
        json!({"name": "x", "kind": "http", "url": "http://127.0.0.1:9/mcp", "oauth": true}),
        json!({"name": "x", "kind": "carrier-pigeon"}),
    ];
    for raw in bad {
        assert!(f.servers.add(&raw).is_err(), "{raw}");
    }
    assert!(lock(&f.servers.list).is_empty());
    // Plain HTTP on this computer is allowed (a local server, a test).
    f.servers
        .add(&json!({"name": "local", "kind": "http", "url": "http://127.0.0.1:9/mcp"}))
        .unwrap();
    assert!(
        f.servers
            .add(&json!({"name": "LOCAL", "kind": "http", "url": "http://127.0.0.1:9/mcp"}))
            .is_err(),
        "names are unique, ignoring case"
    );
}

#[test]
fn at_most_thirty_two_servers_can_be_added() {
    let f = fixture();
    for i in 0..MAX_USER_SERVERS {
        f.servers
            .add(&json!({"name": format!("s{i}"), "command": "srv"}))
            .unwrap();
    }
    assert_eq!(MAX_USER_SERVERS, 32);
    assert_eq!(
        f.servers
            .add(&json!({"name": "one-more", "command": "srv"})),
        Err(McpError::Limit)
    );
    let imported = f
        .servers
        .import(&json!({"json": {"mcpServers": {"late": {"command": "srv"}}}}))
        .unwrap();
    assert_eq!(imported["added"].as_array().unwrap().len(), 0);
    assert_eq!(imported["skipped"][0]["name"], "late");
}

#[test]
fn a_claude_style_json_file_is_imported_with_credentials_kept_as_secrets() {
    let f = fixture();
    let doc = r#"{"mcpServers": {
        "github": {"command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"],
                   "env": {"GITHUB_PERSONAL_ACCESS_TOKEN": "ghp_fixture_value_1234567890", "LOG_LEVEL": "info"}},
        "linear": {"type": "http", "url": "https://mcp.linear.app/mcp",
                   "headers": {"Authorization": "Bearer fixture-bearer-value", "X-Team": "eng"}},
        "legacy": {"url": "https://legacy.example.com/sse"},
        "broken": {"command": "srv", "env": {"LD_PRELOAD": "/evil.so"}},
        "empty": {}
    }}"#;
    let out = f.servers.import(&json!({"json": doc})).unwrap();
    let added: Vec<_> = out["added"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["name"].as_str().unwrap().to_owned(),
                s["kind"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        added,
        [
            ("github".to_owned(), "stdio".to_owned()),
            ("legacy".to_owned(), "sse".to_owned()),
            ("linear".to_owned(), "http".to_owned()),
        ]
    );
    let skipped: Vec<_> = out["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(skipped, ["broken", "empty"]);
    let file = std::fs::read_to_string(f.root.join("mcp/servers.json")).unwrap();
    for secret in ["ghp_fixture_value_1234567890", "fixture-bearer-value"] {
        assert!(!file.contains(secret), "{file}");
        assert!(!out.to_string().contains(secret));
    }
    assert!(file.contains("\"info\""), "a plain value is kept as it is");
    assert_eq!(
        f.secrets
            .get("github", "env:GITHUB_PERSONAL_ACCESS_TOKEN")
            .unwrap()
            .unwrap()
            .as_str(),
        "ghp_fixture_value_1234567890"
    );
    assert_eq!(
        f.secrets
            .get("linear", "header:authorization")
            .unwrap()
            .unwrap()
            .as_str(),
        "Bearer fixture-bearer-value"
    );
    assert!(f.servers.import(&json!({"json": "not json"})).is_err());
    assert!(f
        .servers
        .import(&json!({"json": "{\"mcpServers\": {}}"}))
        .is_err());
}

#[test]
fn an_update_keeps_a_secret_not_given_again_and_removing_forgets_it() {
    let f = fixture();
    f.servers.add(&stub_input("notes")).unwrap();
    let mut update = stub_input("notes");
    update["env"]["STUB_SECRET"] = json!({"secret": true});
    update["env"]["MODE"] = json!("fast");
    f.servers.update(&update).unwrap();
    assert_eq!(
        f.secrets
            .get("notes", "env:STUB_SECRET")
            .unwrap()
            .unwrap()
            .as_str(),
        SECRET
    );
    // A secret dropped from the server is forgotten.
    let mut update = stub_input("notes");
    update["env"] = json!({stub_server::STUB_ENV: "1"});
    f.servers.update(&update).unwrap();
    assert!(f.secrets.get("notes", "env:STUB_SECRET").unwrap().is_none());

    f.servers.add(&stub_input("other")).unwrap();
    f.servers.remove("other").unwrap();
    assert!(f.secrets.get("other", "env:STUB_SECRET").unwrap().is_none());
    assert!(matches!(
        f.servers.remove("other"),
        Err(McpError::NotFound(_))
    ));
    let types: Vec<_> = lock(&f.events).iter().map(|(t, _)| t.clone()).collect();
    assert_eq!(
        types,
        [
            "MCP.SERVER.ADDED",
            "MCP.SERVER.UPDATED",
            "MCP.SERVER.UPDATED",
            "MCP.SERVER.ADDED",
            "MCP.SERVER.REMOVED"
        ]
    );
}

#[test]
fn a_remote_server_without_a_sign_in_is_not_offered_one() {
    let f = fixture();
    f.servers
        .add(&json!({"name": "docs", "kind": "http", "url": "https://mcp.example.com/mcp"}))
        .unwrap();
    assert!(f.servers.oauth_start("docs").is_err());
    assert!(f.servers.oauth_disconnect("docs").is_ok());
    assert!(matches!(
        f.servers.oauth_start("nope"),
        Err(McpError::NotFound(_))
    ));
}

#[test]
fn replies_are_capped_and_non_text_items_noted() {
    let big = "a".repeat(MAX_REPLY_BYTES + 10);
    let result = McpToolResult {
        content: json!([{"type": "image", "data": "xx"}, {"type": "text", "text": big}]),
        structured: None,
        is_error: false,
    };
    let out = reply_for_agent(&result, &[]);
    assert_eq!(out["content"][0]["text"], "[image content omitted]");
    assert_eq!(out["truncated"], true);
    assert!(out["content"][1]["text"].as_str().unwrap().len() <= MAX_REPLY_BYTES);
    let scrubbed = scrub_value(
        &json!({"api_key": "abc", "note": "Bearer abcdefghijklmnop"}),
        &[],
    );
    assert_eq!(scrubbed["api_key"], "[REDACTED]");
    assert!(!scrubbed["note"]
        .as_str()
        .unwrap()
        .contains("abcdefghijklmnop"));
}
