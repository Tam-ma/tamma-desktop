//! Model lists from an ACP session (`session/new` → `configOptions` or `models`), including
//! replays of the real Kimi Code 2.6.3 exchange (recorded without prompts, scrubbed of paths
//! and session ids).

use super::*;

const KIMI_SIGNED_IN: &str = include_str!("../fixtures/kimi-code-2.6.3-acp/signed-in.jsonl");
const KIMI_SIGNED_OUT: &str = include_str!("../fixtures/kimi-code-2.6.3-acp/signed-out.jsonl");

fn kimi() -> DriverKind {
    DriverKind::AcpRegistry("kimi-code".into())
}

/// A registry account whose `config.binary` is a real file (the mock launcher never runs it).
fn registry_ctx(f: &Fixture) -> DriverContext {
    let bin = f.root.join("kimi-bin");
    std::fs::write(&bin, "").unwrap();
    let mut ctx = f.ctx.clone();
    ctx.instance.config = json!({"binary": bin.to_string_lossy()});
    ctx
}

/// A driver whose catalog grace is far longer than a normal list call takes (two minutes), so a
/// call that ends well within [`NO_GRACE_WAIT`] proved the driver did not wait the grace out; a
/// driver that did fails the named assertion after the grace.
fn long_grace(launcher: &Arc<MockLauncher>) -> AcpDriver {
    AcpDriver::new(kimi())
        .with_launcher(launcher.clone())
        .with_limits(RpcLimits {
            catalog_grace: Duration::from_secs(120),
            ..limits()
        })
}

/// Half of [`long_grace`]'s grace: far beyond a list call on a loaded runner.
const NO_GRACE_WAIT: Duration = Duration::from_secs(60);

/// Nothing more is sent until the driver lets the process go: no prompt, no other call.
fn expect_nothing_more(a: &Agent) {
    if let Ok(frame) = a.rx.recv_timeout(WAIT) {
        panic!("unexpected frame after the model list: {frame}");
    }
}

/// Replays a recording: a `client` line is the request the driver must send next; an `agent`
/// line is sent back, a response taking the id of the request it answers.
fn replay(recording: &'static str) -> Script {
    script(move |a| {
        let mut request = Value::Null;
        for line in recording.lines() {
            let entry: Value = serde_json::from_str(line).unwrap();
            if let Some(method) = entry["client"].as_str() {
                request = a.expect(method);
            } else {
                let mut frame = entry["agent"].clone();
                if frame.get("id").is_some() {
                    frame["id"] = request["id"].clone();
                }
                a.emit(frame);
            }
        }
        expect_nothing_more(&a);
    })
}

#[test]
fn kimi_code_lists_the_models_its_session_offers_and_deletes_the_session() {
    let f = fixture("acpRegistry:kimi-code", json!({}));
    let ctx = registry_ctx(&f);
    let launcher = MockLauncher::with(vec![replay(KIMI_SIGNED_IN)]);
    let driver = acp(kimi(), &launcher);
    assert_eq!(
        driver.discover_models(&ctx).unwrap(),
        [
            "kimi-code/kimi-for-coding",
            "kimi-code/kimi-for-coding-highspeed",
            "kimi-code/k3",
            "kimi-code/k3-256k",
            "kimi-code/k3.1-pro",
            "kimi-code/k3.1-pro-highspeed",
        ]
    );
    drop(driver);
    launcher.join();
}

#[test]
fn kimi_code_signed_out_is_not_signed_in() {
    let f = fixture("acpRegistry:kimi-code", json!({}));
    let ctx = registry_ctx(&f);
    let launcher = MockLauncher::with(vec![replay(KIMI_SIGNED_OUT)]);
    let driver = acp(kimi(), &launcher);
    assert_eq!(
        driver.discover_models(&ctx).unwrap_err().kind,
        ErrorKind::AuthExpired
    );
    drop(driver);
    launcher.join();
}

/// An agent that names one model at first and settles its catalog in a `config_option_update`
/// (grouped choices): other updates are not the catalog, and a refused close changes nothing.
#[test]
fn a_catalog_settled_after_the_session_opens_is_awaited() {
    let f = fixture("acpRegistry:kimi-code", json!({}));
    let ctx = registry_ctx(&f);
    let launcher = MockLauncher::with(vec![script(|a| {
        acp_handshake(&a, json!({"sessionCapabilities": {"close": {}}}));
        let new = a.expect("session/new");
        assert_eq!(new["params"]["mcpServers"], json!([]));
        a.reply(
            &new,
            json!({"sessionId": "s-1", "models": {"currentModelId": "first",
                "availableModels": [{"modelId": "first", "name": "First"}]}}),
        );
        a.notify(
            "session/update",
            update(
                "s-1",
                json!({"sessionUpdate": "available_commands_update", "availableCommands": []}),
            ),
        );
        a.notify(
            "session/update",
            update(
                "other",
                json!({"sessionUpdate": "config_option_update", "configOptions": []}),
            ),
        );
        a.notify(
            "session/update",
            update(
                "s-1",
                json!({"sessionUpdate": "config_option_update", "configOptions": [
                    {"type": "select", "id": "thinking", "category": "thought_level", "currentValue": "high",
                     "options": [{"value": "high", "name": "High"}]},
                    {"type": "select", "id": "model", "category": "model", "currentValue": "first",
                     "options": [
                        {"group": "fast", "name": "Fast", "options": [{"value": "first", "name": "First"}]},
                        {"group": "deep", "name": "Deep", "options": [
                            {"value": "second", "name": "Second"}, {"value": "first", "name": "Again"}]}
                     ]}
                ]}),
            ),
        );
        let close = a.expect("session/close");
        assert_eq!(close["params"]["sessionId"], "s-1");
        a.fail(&close, -32603, "close failed");
        expect_nothing_more(&a);
    })]);
    let driver = acp(kimi(), &launcher);
    assert_eq!(driver.discover_models(&ctx).unwrap(), ["first", "second"]);
    drop(driver);
    launcher.join();
}

/// When nothing settles within the grace, the last catalog seen is the answer: one model from
/// a late update, or none at all (the tool has no list).
#[test]
fn without_a_settled_catalog_the_last_one_seen_is_the_answer() {
    let f = fixture("acpRegistry:kimi-code", json!({}));
    let ctx = registry_ctx(&f);
    let launcher = MockLauncher::with(vec![
        script(|a| {
            acp_handshake(&a, json!({}));
            let new = a.expect("session/new");
            a.reply(&new, json!({"sessionId": "s-1"}));
            a.notify(
                "session/update",
                update(
                    "s-1",
                    json!({"sessionUpdate": "config_option_update", "configOptions": [
                        {"type": "select", "id": "model", "category": "model", "currentValue": "only",
                         "options": [{"value": "only", "name": "Only"}]}]}),
                ),
            );
            // The agent offers neither delete nor close: the session is only left behind.
            expect_nothing_more(&a);
        }),
        // A peer that exits after opening the session ends the wait at once.
        script(|a| {
            acp_handshake(&a, json!({}));
            let new = a.expect("session/new");
            a.reply(&new, json!({"sessionId": "s-2"}));
        }),
    ]);
    let driver = acp(kimi(), &launcher);
    assert_eq!(driver.discover_models(&ctx).unwrap(), ["only"]);
    drop(driver);
    let driver = long_grace(&launcher);
    let started = Instant::now();
    let err = driver.discover_models(&ctx).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unsupported, "{err:?}");
    assert!(
        started.elapsed() < NO_GRACE_WAIT,
        "the closed pipe did not end the wait"
    );
    drop(driver);
    launcher.join();
}

/// An update that lists no model (a mode change, an empty option set) is not a new catalog: the
/// model `session/new` named stays the answer. Two or more models from `session/new`'s
/// `models.availableModels` are the answer at once, with no wait.
#[test]
fn an_update_without_models_keeps_the_catalog_the_session_named() {
    let f = fixture("acpRegistry:kimi-code", json!({}));
    let ctx = registry_ctx(&f);
    let launcher = MockLauncher::with(vec![
        script(|a| {
            acp_handshake(&a, json!({"sessionCapabilities": {"delete": {}}}));
            let new = a.expect("session/new");
            a.reply(
                &new,
                json!({"sessionId": "s-1", "models": {"currentModelId": "only",
                    "availableModels": [{"modelId": "only", "name": "Only"}]}}),
            );
            for options in [
                json!([]),
                json!([{"type": "select", "id": "mode", "category": "mode", "currentValue": "plan",
                    "options": [{"value": "plan", "name": "Plan"}]}]),
            ] {
                a.notify(
                    "session/update",
                    update(
                        "s-1",
                        json!({"sessionUpdate": "config_option_update", "configOptions": options}),
                    ),
                );
            }
            let delete = a.expect("session/delete");
            assert_eq!(delete["params"]["sessionId"], "s-1");
            a.reply(&delete, json!({}));
            expect_nothing_more(&a);
        }),
        script(|a| {
            acp_handshake(&a, json!({"sessionCapabilities": {"delete": {}}}));
            let new = a.expect("session/new");
            a.reply(
                &new,
                json!({"sessionId": "s-2", "models": {"currentModelId": "a",
                    "availableModels": [{"modelId": "a"}, {"modelId": "b"}]}}),
            );
            let delete = a.expect("session/delete");
            a.reply(&delete, json!({}));
            expect_nothing_more(&a);
        }),
    ]);
    let driver = acp(kimi(), &launcher);
    assert_eq!(driver.discover_models(&ctx).unwrap(), ["only"]);
    drop(driver);
    // Nothing follows `session/new`: two models are the answer without waiting for an update.
    let driver = long_grace(&launcher);
    let started = Instant::now();
    assert_eq!(driver.discover_models(&ctx).unwrap(), ["a", "b"]);
    assert!(
        started.elapsed() < NO_GRACE_WAIT,
        "two models from session/new waited for an update"
    );
    drop(driver);
    launcher.join();
}

/// A list call that fails says why; it is never reported as a tool without a list.
#[test]
fn a_failed_session_is_a_failed_list_call() {
    let f = fixture("acpRegistry:kimi-code", json!({}));
    let ctx = registry_ctx(&f);
    let launcher = MockLauncher::with(vec![
        script(|a| {
            acp_handshake(&a, json!({}));
            let new = a.expect("session/new");
            a.fail(&new, -32603, "Internal error: workspace is not trusted");
            expect_nothing_more(&a);
        }),
        script(|a| {
            acp_handshake(&a, json!({}));
            let new = a.expect("session/new");
            a.reply(&new, json!({}));
            expect_nothing_more(&a);
        }),
    ]);
    let driver = acp(kimi(), &launcher);
    let err = driver.discover_models(&ctx).unwrap_err();
    assert!(
        !matches!(err.kind, ErrorKind::Unsupported | ErrorKind::AuthExpired),
        "{err:?}"
    );
    assert!(err.message.contains("workspace is not trusted"), "{err:?}");
    drop(driver);
    let driver = acp(kimi(), &launcher);
    let err = driver.discover_models(&ctx).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unknown, "{err:?}");
    drop(driver);
    launcher.join();
}
