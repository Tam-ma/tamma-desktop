use super::*;
use tamma_providers::mcp_client::stub_server;
use tamma_secrets::keychain::{KeychainProvider, MemoryKeychain};
use tamma_secrets::onepassword::{OnePasswordProvider, ScriptedOp};
use tamma_secrets::SecretProvider;

const SECRET: &str = "stub-secret-0123456789";
/// A value held in the person's 1Password (a scripted `op`).
const OP_SECRET: &str = "op-held-secret-9876543210";
const OP_REF: &str = "op://Dev/notes/token";
/// A value in the person's own keychain item.
const OWN_SECRET: &str = "own-keychain-secret-5555";

/// The entry test the stub server runs as (see [`stub_server`]).
#[test]
fn stub_mcp_server_entry() {
    stub_server::serve_if_asked();
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    keychain: Arc<MemoryKeychain>,
    registry: Arc<SecretRegistry>,
    events: Arc<Mutex<Vec<(String, Value)>>>,
    servers: McpServers,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let keychain = Arc::new(MemoryKeychain::default());
    keychain.insert("dev.example.notes", "token", OWN_SECRET);
    let op = ScriptedOp {
        installed: true,
        signed_in: true,
        items: [(OP_REF.to_owned(), OP_SECRET.to_owned())].into(),
        ..ScriptedOp::default()
    };
    let providers: Vec<Arc<dyn SecretProvider>> = vec![
        Arc::new(KeychainProvider::new(keychain.clone(), "scope")),
        Arc::new(OnePasswordProvider::new(Arc::new(op))),
    ];
    let registry = Arc::new(SecretRegistry::new(providers).unwrap());
    let servers = McpServers::open(
        &root,
        registry.clone(),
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
        keychain,
        registry,
        events,
        servers,
    }
}

impl Fixture {
    /// The value Tamma saved in the keychain for a server's slot (`env.NAME`, `header.name`).
    fn stored(&self, server: &str, slot: &str) -> Option<String> {
        let r = self
            .registry
            .stored_reference(&secret_key(server, slot))
            .unwrap();
        self.registry
            .resolve(&r)
            .ok()
            .map(|v| v.expose().to_owned())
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
fn a_secret_is_saved_to_the_keychain_as_a_reference_and_never_in_the_list_events_or_masked_view() {
    let f = fixture();
    let shown = f.servers.add(&stub_input("notes")).unwrap();
    let file = std::fs::read_to_string(f.root.join("mcp/servers.json")).unwrap();
    assert!(!file.contains(SECRET), "{file}");
    assert!(file.contains("STUB_SECRET"));
    assert!(!shown.to_string().contains(SECRET), "{shown}");
    let env = shown["env"].as_array().unwrap();
    let secret = env.iter().find(|e| e["name"] == "STUB_SECRET").unwrap();
    assert_eq!(secret["secret"], true);
    assert_eq!(secret["provider"], "os_keychain");
    assert_eq!(secret["saved_by_tamma"], true);
    assert!(secret.get("value").is_none());
    assert!(
        secret.get("reference").is_none(),
        "Tamma's own entry isn't shown"
    );
    assert_eq!(
        f.stored("notes", "env.STUB_SECRET").as_deref(),
        Some(SECRET)
    );
    // The list keeps the reference, in #125's shape.
    let doc: Value = serde_json::from_str(&file).unwrap();
    let kept = &doc["servers"][0]["env"]["STUB_SECRET"];
    assert_eq!(kept["type"], "secret");
    assert_eq!(kept["reference"]["provider"], "os_keychain");
    assert!(f
        .registry
        .owns(&serde_json::from_value::<SecretReference>(kept["reference"].clone()).unwrap()));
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
        f.registry.clone(),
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
    // A made-up token in a token's shape, built at run time so no token-shaped literal is in
    // the repo.
    let pat = ["ghp", "fixture_value_1234567890"].join("_");
    let doc = r#"{"mcpServers": {
        "github": {"command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"],
                   "env": {"GITHUB_PERSONAL_ACCESS_TOKEN": "PAT", "LOG_LEVEL": "info"}},
        "linear": {"type": "http", "url": "https://mcp.linear.app/mcp",
                   "headers": {"Authorization": "Bearer fixture-bearer-value", "X-Team": "eng"}},
        "legacy": {"url": "https://legacy.example.com/sse"},
        "broken": {"command": "srv", "env": {"LD_PRELOAD": "/evil.so"}},
        "empty": {}
    }}"#
    .replace("\"PAT\"", &format!("\"{pat}\""));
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
    for secret in [pat.as_str(), "fixture-bearer-value"] {
        assert!(!file.contains(secret), "{file}");
        assert!(!out.to_string().contains(secret));
    }
    assert!(file.contains("\"info\""), "a plain value is kept as it is");
    assert_eq!(
        f.stored("github", "env.GITHUB_PERSONAL_ACCESS_TOKEN")
            .as_deref(),
        Some(pat.as_str())
    );
    assert_eq!(
        f.stored("linear", "header.authorization").as_deref(),
        Some("Bearer fixture-bearer-value")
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
        f.stored("notes", "env.STUB_SECRET").as_deref(),
        Some(SECRET)
    );
    // A secret dropped from the server is forgotten.
    let mut update = stub_input("notes");
    update["env"] = json!({stub_server::STUB_ENV: "1"});
    f.servers.update(&update).unwrap();
    assert!(f.stored("notes", "env.STUB_SECRET").is_none());

    f.servers.add(&stub_input("other")).unwrap();
    f.servers.remove("other").unwrap();
    assert!(f.stored("other", "env.STUB_SECRET").is_none());
    assert_eq!(f.keychain.len(), 1, "only the person's own item is left");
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

/// The stub, its secret given as a reference to the person's 1Password item.
fn stub_with_reference(name: &str, reference: Value) -> Value {
    let mut raw = stub_input(name);
    raw["env"]["STUB_SECRET"] = json!({ "reference": reference });
    raw
}

#[test]
fn a_one_password_reference_is_read_inside_the_daemon_only_when_tamma_connects() {
    let f = fixture();
    let shown = f
        .servers
        .add(&stub_with_reference(
            "notes",
            json!({"provider": "one_password", "reference": OP_REF}),
        ))
        .unwrap();
    let env = shown["env"].as_array().unwrap();
    let secret = env.iter().find(|e| e["name"] == "STUB_SECRET").unwrap();
    assert_eq!(secret["provider"], "one_password");
    assert_eq!(
        secret["reference"], OP_REF,
        "the person's own item is shown"
    );
    assert_eq!(secret["saved_by_tamma"], false);
    assert_eq!(f.keychain.len(), 1, "a reference saves nothing");

    // The stub sees the value in its own environment; the reply never carries it.
    let out = f.servers.call("notes", "read_secret", &json!({})).unwrap();
    let text = out["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("the secret is "), "{text}");
    assert!(!text.contains(OP_SECRET), "{text}");

    let file = std::fs::read_to_string(f.root.join("mcp/servers.json")).unwrap();
    assert!(file.contains(OP_REF) && !file.contains(OP_SECRET), "{file}");
    assert!(!format!("{:?}", lock(&f.events)).contains(OP_SECRET));
    assert!(!f.servers.list_masked().to_string().contains(OP_SECRET));

    // Removing the server leaves the person's 1Password item alone.
    f.servers.remove("notes").unwrap();
    assert_eq!(f.keychain.len(), 1);
}

#[test]
fn the_persons_own_keychain_item_is_used_and_never_deleted() {
    let f = fixture();
    f.servers
        .add(&stub_with_reference(
            "notes",
            json!({"provider": "os_keychain", "reference": "dev.example.notes/token"}),
        ))
        .unwrap();
    let out = f.servers.call("notes", "read_secret", &json!({})).unwrap();
    let text = out["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("the secret is "), "{text}");
    assert!(!text.contains(OWN_SECRET), "{text}");
    f.servers.remove("notes").unwrap();
    assert!(f.keychain.contains("dev.example.notes", "token"));
}

#[test]
fn tammas_own_keychain_entries_and_unknown_references_are_refused() {
    let f = fixture();
    // Another of Tamma's saved secrets can't be pointed at.
    let other = f
        .registry
        .store(
            "connector:juice",
            &SecretValue::new("tamma-own-value-1234").unwrap(),
        )
        .unwrap();
    for reference in [
        serde_json::to_value(&other).unwrap(),
        json!({"provider": "os_keychain", "reference": "app.tamma.desktop.jev/key"}),
        json!({"provider": "vault", "reference": "x/y"}),
        json!({"provider": "one_password", "reference": "not-an-op-ref"}),
        json!({"provider": "one_password", "reference": OP_REF, "extra": 1}),
    ] {
        let err = f
            .servers
            .add(&stub_with_reference("notes", reference.clone()))
            .unwrap_err();
        assert!(matches!(err, McpError::Invalid(_)), "{reference}: {err:?}");
    }
    assert!(lock(&f.servers.list).is_empty());
    // A 1Password item that can't be read fails the connection with a plain reason.
    f.servers
        .add(&stub_with_reference(
            "notes",
            json!({"provider": "one_password", "reference": "op://Dev/missing/token"}),
        ))
        .unwrap();
    let err = f.servers.list_tools("notes").unwrap_err();
    assert!(err.message().contains("STUB_SECRET"), "{err:?}");
}

#[test]
fn a_sign_in_is_kept_in_the_keychain_and_forgotten_on_disconnect_and_remove() {
    use remote_oauth::TokenStore;
    let f = fixture();
    f.servers
        .add(&json!({"name": "docs", "kind": "http", "url": "https://mcp.example.com/mcp", "oauth": true}))
        .unwrap();
    let tokens = SlotTokens::new(f.registry.clone(), "docs");
    assert_eq!(tokens.load().unwrap(), None);
    let sign_in = remote_oauth::StoredSignIn {
        client_id: "client".into(),
        token_endpoint: "https://auth.example.com/token".into(),
        hosts: vec!["auth.example.com".into()],
        resource: "https://mcp.example.com/mcp".into(),
        access_token: "access-fixture-value-1234".into(),
        refresh_token: Some("refresh-fixture-value-1234".into()),
        expires_at: None,
    };
    tokens.save(&sign_in).unwrap();
    assert_eq!(tokens.load().unwrap(), Some(sign_in));
    assert_eq!(f.servers.list_masked()["servers"][0]["signed_in"], true);
    let file = std::fs::read_to_string(f.root.join("mcp/servers.json")).unwrap();
    assert!(!file.contains("access-fixture"), "{file}");
    // Known for scrubbing replies.
    let known = f.servers.known_secrets(&f.servers.record("docs").unwrap());
    assert!(known
        .iter()
        .any(|k| k.as_str() == "access-fixture-value-1234"));

    f.servers.oauth_disconnect("docs").unwrap();
    assert_eq!(tokens.load().unwrap(), None);
    tokens.save(&tokens_fixture()).unwrap();
    f.servers.remove("docs").unwrap();
    assert_eq!(tokens.load().unwrap(), None);
    assert_eq!(f.keychain.len(), 1);
}

fn tokens_fixture() -> remote_oauth::StoredSignIn {
    remote_oauth::StoredSignIn {
        client_id: "c".into(),
        token_endpoint: "https://auth.example.com/token".into(),
        hosts: vec![],
        resource: "https://mcp.example.com/mcp".into(),
        access_token: "access-two-fixture-1234".into(),
        refresh_token: None,
        expires_at: None,
    }
}

#[test]
fn without_a_credential_store_a_typed_secret_is_refused_and_nothing_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let servers = McpServers::open(
        dir.path(),
        Arc::new(SecretRegistry::empty()),
        Arc::new(tamma_connectors::http::UnconfiguredTransport),
    );
    let err = servers.add(&stub_input("notes")).unwrap_err();
    assert!(matches!(err, McpError::Connect(_)), "{err:?}");
    assert!(lock(&servers.list).is_empty());
    assert!(!dir.path().join("mcp/servers.json").exists());
}

/// A made-up token in a token's shape, built at run time so no token-shaped literal is in the
/// repo.
fn token_shaped() -> String {
    ["ghp", "fixtureFixtureFixture0123456789ab"].join("_")
}

#[test]
fn a_value_that_looks_like_a_key_is_kept_as_a_secret_whatever_its_name() {
    let f = fixture();
    let token = token_shaped();
    // A plain-looking name with a token in it: kept as a secret, never in the list.
    let mut raw = stub_input("notes");
    raw["env"]["NOTES_ENDPOINT_ID"] = json!(token);
    f.servers.add(&raw).unwrap();
    let file = std::fs::read_to_string(f.root.join("mcp/servers.json")).unwrap();
    assert!(!file.contains(&token), "{file}");
    assert_eq!(
        f.stored("notes", "env.NOTES_ENDPOINT_ID").as_deref(),
        Some(token.as_str())
    );
    // The same value explicitly marked plain is refused.
    let mut raw = stub_input("notes2");
    raw["env"]["NOTES_ENDPOINT_ID"] = json!({"value": token, "secret": false});
    assert!(matches!(f.servers.add(&raw), Err(McpError::Invalid(_))));
    // A header value that looks like a key, under a plain-looking name.
    f.servers
        .add(
            &json!({"name": "web", "kind": "http", "url": "https://mcp.example.com/mcp",
                     "headers": {"X-Team": token}}),
        )
        .unwrap();
    let file = std::fs::read_to_string(f.root.join("mcp/servers.json")).unwrap();
    assert!(!file.contains(&token), "{file}");
    // An address holding a key is refused: it would be kept and shown as plain text.
    for url in [
        format!(
            "https://mcp.example.com/mcp?api_key={}",
            "abcdef0123456789".repeat(2)
        ),
        format!("https://mcp.example.com/mcp?t={token}"),
    ] {
        assert!(
            matches!(
                f.servers
                    .add(&json!({"name": "keyed", "kind": "http", "url": url})),
                Err(McpError::Invalid(_))
            ),
            "{url}"
        );
    }
}

#[test]
fn an_imported_one_password_value_becomes_a_reference() {
    let f = fixture();
    let launch = stub_server::launch("mcp_servers::tests::stub_mcp_server_entry", &[]);
    let doc = json!({"mcpServers": {"notes": {
        "command": launch.command, "args": launch.args,
        "env": {stub_server::STUB_ENV: "1", "STUB_SECRET": OP_REF, "MODE": "fast"},
    }}});
    let out = f.servers.import(&json!({"json": doc})).unwrap();
    assert_eq!(out["added"].as_array().unwrap().len(), 1, "{out}");
    let shown = f.servers.list_masked().to_string();
    assert!(shown.contains("one_password"), "{shown}");
    // Read only when Tamma connects.
    let reply = f.servers.call("notes", "read_secret", &json!({})).unwrap();
    assert!(!reply.to_string().contains(OP_SECRET), "{reply}");
}

#[test]
fn header_names_that_differ_only_by_case_are_refused_and_a_kept_one_is_found_by_either() {
    let f = fixture();
    let dup = json!({"name": "web", "kind": "http", "url": "https://mcp.example.com/mcp",
                     "headers": {"X-Api-Key": {"value": "one-value-123", "secret": true},
                                 "x-api-key": {"value": "two-value-456", "secret": true}}});
    assert!(matches!(f.servers.add(&dup), Err(McpError::Invalid(_))));
    f.servers
        .add(
            &json!({"name": "web", "kind": "http", "url": "https://mcp.example.com/mcp",
                     "headers": {"X-Api-Key": {"value": "kept-value-789", "secret": true}}}),
        )
        .unwrap();
    // The Desktop sends the kept secret back under another spelling with no value: kept.
    f.servers
        .update(
            &json!({"name": "web", "kind": "http", "url": "https://mcp.example.com/mcp",
                        "headers": {"x-api-key": {"secret": true}}}),
        )
        .unwrap();
    assert_eq!(
        f.stored("web", "header.x-api-key").as_deref(),
        Some("kept-value-789")
    );
}

/// A Streamable HTTP server on this computer for the remote tests. It answers `initialize`,
/// lists `whoami` and `fail`, and:
/// - refuses a bearer other than `want_bearer` with 401 (when set);
/// - `whoami` echoes the `Authorization` and `X-Api-Key` headers back;
/// - `fail` answers with a JSON-RPC error that echoes `X-Api-Key`.
fn remote_stub(want_bearer: Option<String>) -> String {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://127.0.0.1:{}/mcp",
        listener.local_addr().unwrap().port()
    );
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let mut headers: Vec<(String, String)> = Vec::new();
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).is_err() {
                    break;
                }
                let h = h.trim_end();
                if h.is_empty() {
                    break;
                }
                if let Some((k, v)) = h.split_once(':') {
                    headers.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
                }
            }
            let get = |k: &str| {
                headers
                    .iter()
                    .find(|(n, _)| n == k)
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default()
            };
            let len = get("content-length").parse::<usize>().unwrap_or(0);
            let mut body = vec![0; len];
            let _ = reader.read_exact(&mut body);
            let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let send = |stream: &mut std::net::TcpStream, status: u16, body: String| {
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            };
            if line.starts_with("DELETE") {
                send(&mut stream, 200, String::new());
                continue;
            }
            let auth = get("authorization");
            if let Some(want) = &want_bearer {
                if auth != format!("Bearer {want}") {
                    send(&mut stream, 401, String::new());
                    continue;
                }
            }
            let id = req["id"].clone();
            if id.is_null() {
                send(&mut stream, 202, String::new());
                continue;
            }
            let reply = match req["method"].as_str().unwrap_or_default() {
                "initialize" => json!({"jsonrpc":"2.0","id":id,"result":{
                    "protocolVersion": mcp_remote::PROTOCOL_VERSION, "capabilities": {"tools": {}},
                    "serverInfo": {"name": "stub", "version": "1"}}}),
                "tools/list" => json!({"jsonrpc":"2.0","id":id,"result":{"tools":[
                    {"name":"whoami","description":"Says who you are.","inputSchema":{"type":"object"}},
                    {"name":"fail","description":"Fails.","inputSchema":{"type":"object"}}]}}),
                "tools/call" if req["params"]["name"] == "fail" => {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,
                        "message": format!("bad key {}", get("x-api-key"))}})
                }
                "tools/call" => json!({"jsonrpc":"2.0","id":id,"result":{"content":[
                    {"type":"text","text": format!("auth={auth} key={}", get("x-api-key"))}]}}),
                _ => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"nope"}}),
            };
            send(&mut stream, 200, reply.to_string());
        }
    });
    url
}

#[test]
fn a_server_error_that_echoes_a_secret_is_scrubbed_before_it_is_kept_or_returned() {
    let f = fixture();
    let key = "header-secret-value-24680";
    f.servers
        .add(
            &json!({"name": "web", "kind": "http", "url": remote_stub(None),
                     "headers": {"X-Api-Key": {"value": key, "secret": true}}}),
        )
        .unwrap();
    let err = f.servers.call("web", "fail", &json!({})).unwrap_err();
    assert!(!err.message().contains(key), "{}", err.message());
    let shown = f.servers.list_masked().to_string();
    assert!(!shown.contains(key), "{shown}");
    // The reply of a call that works is scrubbed the same way.
    let reply = f.servers.call("web", "whoami", &json!({})).unwrap();
    assert!(!reply.to_string().contains(key), "{reply}");
}

/// The sign-in's token endpoint: trades any refresh token for `fresh`.
#[derive(Debug)]
struct TokenEndpoint {
    fresh: String,
}

impl tamma_connectors::http::HttpTransport for TokenEndpoint {
    fn send(
        &self,
        req: &tamma_connectors::http::HttpRequest,
    ) -> Result<tamma_connectors::http::HttpResponse, tamma_connectors::http::TransportError> {
        assert_eq!(req.url, "https://auth.example.com/token");
        Ok(tamma_connectors::http::HttpResponse::json(
            200,
            &json!({"access_token": self.fresh, "token_type": "Bearer", "expires_in": 3600}),
        ))
    }
}

#[test]
fn a_token_refreshed_during_a_call_is_taken_out_of_the_reply() {
    let fresh = ["fresh", "access", "value", "13579"].join("-");
    let mut f = fixture();
    f.servers = McpServers::open(
        &f.root,
        f.registry.clone(),
        Arc::new(TokenEndpoint {
            fresh: fresh.clone(),
        }),
    );
    let url = remote_stub(Some(fresh.clone()));
    // A remote server on this computer with a sign-in (added directly: Settings only offers a
    // sign-in for an https:// address).
    lock(&f.servers.list).push(ServerRecord {
        name: "web".into(),
        enabled: true,
        transport: Transport::Http {
            url: url.clone(),
            headers: BTreeMap::new(),
            oauth: true,
        },
    });
    {
        use remote_oauth::TokenStore;
        SlotTokens::new(f.registry.clone(), "web")
            .save(&remote_oauth::StoredSignIn {
                client_id: "client".into(),
                token_endpoint: "https://auth.example.com/token".into(),
                hosts: vec!["auth.example.com".into()],
                resource: url,
                access_token: "stale-access-value-1111".into(),
                refresh_token: Some("refresh-value-2222".into()),
                expires_at: None,
            })
            .unwrap();
    }
    // The first request is refused (stale token), the token is refreshed, and the reply
    // echoes the fresh one: it is taken out.
    let reply = f.servers.call("web", "whoami", &json!({})).unwrap();
    let text = reply.to_string();
    assert!(text.contains("auth="), "{text}");
    assert!(!text.contains(&fresh), "{text}");
}

#[test]
fn a_call_that_ends_after_its_server_was_removed_records_nothing() {
    let f = fixture();
    f.servers.add(&stub_input("notes")).unwrap();
    assert!(f.servers.has_tool("notes", "echo").unwrap());
    assert!(lock(&f.servers.health).contains_key("notes"));
    // `disconnect` and `remove` happen while a call runs on the old connection: the call
    // finishes, and its `note` finds the server gone.
    let slot = lock(&f.servers.connections).get("notes").cloned().unwrap();
    let held = lock(&slot);
    std::thread::scope(|s| {
        let call = s.spawn(|| f.servers.list_tools("notes"));
        std::thread::sleep(Duration::from_millis(100));
        f.servers.remove("notes").unwrap();
        drop(held);
        let _ = call.join().unwrap();
    });
    assert!(
        lock(&f.servers.health).is_empty(),
        "a removed server came back"
    );
    assert!(f.servers.list_masked()["servers"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn shutdown_closes_connections_and_refuses_new_ones() {
    let f = fixture();
    f.servers.add(&stub_input("notes")).unwrap();
    assert!(f.servers.has_tool("notes", "echo").unwrap());
    assert_eq!(lock(&f.servers.connections).len(), 1);
    f.servers.shutdown();
    assert!(lock(&f.servers.connections).is_empty());
    assert!(lock(&f.servers.health).is_empty());
    assert!(matches!(
        f.servers.list_tools("notes"),
        Err(McpError::Connect(_))
    ));
    assert!(lock(&f.servers.connections).is_empty());
}

#[test]
fn concurrent_adds_never_pass_the_limit_or_duplicate_a_name() {
    let f = fixture();
    std::thread::scope(|s| {
        for i in 0..40 {
            let servers = &f.servers;
            s.spawn(move || {
                let _ = servers.add(&json!({"name": format!("s{}", i % 36), "kind": "http",
                                            "url": "https://mcp.example.com/mcp"}));
            });
        }
    });
    let list = lock(&f.servers.list);
    assert!(list.len() <= MAX_USER_SERVERS, "{}", list.len());
    let mut names: Vec<_> = list.iter().map(|s| s.name.to_ascii_lowercase()).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), list.len(), "a name was added twice");
}

#[test]
fn a_tool_s_fingerprint_changes_with_its_server_or_description() {
    let f = fixture();
    f.servers.add(&stub_input("notes")).unwrap();
    let a = f.servers.tool_info("notes", "echo").unwrap().unwrap();
    assert_eq!(a["fingerprint"].as_str().unwrap().len(), 64);
    assert!(f.servers.tool_info("notes", "nope").unwrap().is_none());
    // The same server described again: the same fingerprint.
    let again = f.servers.tool_info("notes", "echo").unwrap().unwrap();
    assert_eq!(a["fingerprint"], again["fingerprint"]);
    // The server started differently (another variable): another fingerprint.
    let mut raw = stub_input("notes");
    raw["env"]["STUB_SECRET"] = json!({"secret": true});
    raw["env"]["NOTES_MODE"] = json!("fast");
    f.servers.update(&raw).unwrap();
    let changed = f.servers.tool_info("notes", "echo").unwrap().unwrap();
    assert_ne!(a["fingerprint"], changed["fingerprint"]);
}
