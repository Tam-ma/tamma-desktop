use super::*;
use crate::driver::CollectingSink;

#[test]
fn finished_tool_updates_publish_structured_content_or_the_raw_fallback_once() {
    for (fields, expected, status) in [
        (
            json!({"content":[{"content":{"text":"first"}},{"text":"second"},{}],"rawOutput":"unused"}),
            "first\nsecond",
            "completed",
        ),
        (
            json!({"rawOutput":"fixture failure"}),
            "fixture failure",
            "failed",
        ),
        (
            json!({"content":[],"rawOutput":{"total":3}}),
            "{\"total\":3}",
            "completed",
        ),
        (json!({"rawOutput":null}), "", "completed"),
    ] {
        let sink = Arc::new(CollectingSink::new());
        let exec = TurnExecutionContext::new(sink.clone());
        let mut turn = AcpTurn {
            session_id: "active".into(),
            ..Default::default()
        };
        let mut update = fields;
        update["sessionUpdate"] = json!("tool_call_update");
        update["toolCallId"] = json!("tool-1");
        update["status"] = json!(status);
        turn.on_update(&json!({"sessionId":"active","update":{"sessionUpdate":"tool_call","toolCallId":"tool-1","title":"fixture"}}),&exec);
        for session in ["other", "active", "active"] {
            turn.on_update(&json!({"sessionId":session,"update":update}), &exec);
        }
        let events = sink.events();
        assert!(
            matches!(&events[..],[TurnEvent::ToolCallStarted{call_id,..},TurnEvent::ToolCallCompleted{call_id:finished,output,is_error}] if call_id=="tool-1" && finished==call_id && output==expected && *is_error==(status=="failed")),
            "{events:?}"
        );
    }
}

#[test]
fn quota_extensions_translate_window_aliases_fraction_and_reset_units() {
    let events = acp_rate_limit_events(&json!({
        "rateLimit":[{"status":"limited","window":"daily","usedPercent":130,"resetsAt":100}],
        "rateLimits":{"id":"weekly","utilization":-0.1,"resetsAtMs":200},
        "quota":{"windowId":"preferred","window":"ignored","id":"ignored","utilization":0.3}
    }));
    let mut observed = Vec::new();
    for event in events {
        let TurnEvent::RateLimitObserved {
            status,
            window_id,
            resets_at_ms,
            utilization,
        } = event
        else {
            panic!("expected quota event")
        };
        observed.push((
            status,
            window_id.unwrap(),
            resets_at_ms,
            utilization.unwrap(),
        ));
    }
    assert_eq!(
        observed,
        [
            ("limited".into(), "daily".into(), Some(100000), 1.0),
            ("allowed".into(), "weekly".into(), Some(200), 0.0),
            ("allowed".into(), "preferred".into(), None, 0.3)
        ]
    );
}

#[test]
fn mcp_session_arguments_and_environment_reach_the_acp_agent() {
    let mut spec = McpServerSpec::new("fixture", "fake-server").arg("--read-only");
    spec.env.insert("FIXTURE_MODE".into(), "catalog".into());
    assert_eq!(
        acp_mcp_servers(&[spec]),
        json!([{"name":"fixture","command":"fake-server","args":["--read-only"],
        "env":[{"name":"FIXTURE_MODE","value":"catalog"}]}])
    );
}

#[test]
fn updates_without_a_title_use_the_agent_tool_kind_or_other() {
    for (meta, label) in [(json!({"kind":"search"}), "search"), (json!({}), "other")] {
        let mut update = meta;
        update["sessionUpdate"] = json!("tool_call");
        update["toolCallId"] = json!("call-1");
        let sink = Arc::new(CollectingSink::new());
        let exec = TurnExecutionContext::new(sink.clone());
        AcpTurn::default().on_update(&json!({"update":update}), &exec);
        assert!(
            matches!(sink.events().as_slice(), [TurnEvent::ToolCallStarted{name,call_id,..}] if name == label && call_id=="call-1")
        );
    }
}

#[test]
fn a_permission_request_is_judged_by_its_raw_input_and_the_files_it_touches() {
    let locations = json!([{"path": "/w/a.rs"}]);
    // The raw input, with the tool call's locations beside it (an agent's own wins).
    assert_eq!(
        acp_tool_input(&json!({"rawInput": {"command": "ls"}, "locations": locations})),
        json!({"command": "ls", "locations": locations})
    );
    assert_eq!(
        acp_tool_input(&json!({"rawInput": {"locations": []}, "locations": locations})),
        json!({"locations": []})
    );
    // A raw input that is not an object stays as it came; none at all leaves the tool call.
    assert_eq!(
        acp_tool_input(&json!({"rawInput": "ls", "locations": locations})),
        json!("ls")
    );
    let bare = json!({"toolCallId": "t1", "kind": "read", "locations": locations});
    assert_eq!(acp_tool_input(&bare), bare);
}
