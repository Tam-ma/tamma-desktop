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
            matches!(&events[..],[TurnEvent::ToolCallStarted{call_id,..},TurnEvent::ToolCallCompleted{call_id:finished,output,is_error,..}] if call_id=="tool-1" && finished==call_id && output==expected && *is_error==(status=="failed")),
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
    // The raw input, with the tool call's locations beside it.
    assert_eq!(
        acp_tool_input(&json!({"rawInput": {"command": "ls"}, "locations": locations})),
        json!({"command": "ls", "locations": locations})
    );
    // Locations the raw input names never hide the tool call's own.
    assert_eq!(
        acp_tool_input(&json!({"rawInput": {"locations": []}, "locations": locations})),
        json!({"locations": locations})
    );
    assert_eq!(
        acp_tool_input(&json!({
            "rawInput": {"locations": [{"path": "/w/b.rs"}]},
            "locations": locations,
        })),
        json!({"locations": [{"path": "/w/b.rs"}, {"path": "/w/a.rs"}]})
    );
    // A raw input that is not an object stays as it came; none at all leaves the tool call.
    assert_eq!(
        acp_tool_input(&json!({"rawInput": "ls", "locations": locations})),
        json!("ls")
    );
    let bare = json!({"toolCallId": "t1", "kind": "read", "locations": locations});
    assert_eq!(acp_tool_input(&bare), bare);
}

#[test]
fn an_acp_edit_is_judged_by_every_file_its_diffs_write() {
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(dir.path()).unwrap();
    std::fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
    let in_folder = root.join("a.rs").to_string_lossy().into_owned();
    let tool = json!({
        "toolCallId": "t1",
        "kind": "edit",
        "title": "Edit a.rs",
        "rawInput": {"path": in_folder},
        "locations": [{"path": in_folder}],
        "content": [
            {"type": "diff", "path": in_folder, "oldText": "a", "newText": "b"},
            {"type": "diff", "path": "/etc/hosts", "oldText": "", "newText": "1.2.3.4 x"},
            {"type": "content", "content": {"type": "text", "text": "/etc/passwd"}},
        ],
    });
    let input = acp_tool_input(&tool);
    assert_eq!(
        input["locations"],
        json!([{"path": in_folder}, {"path": "/etc/hosts"}])
    );
    let req = crate::driver::ApprovalRequest {
        request_id: "r".into(),
        tool_name: crate::tool_actions::acp_tool_name(Some("edit"), Some("Edit a.rs")),
        input,
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Acp),
    };
    let policy = crate::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: true,
        ..Default::default()
    };
    let d = policy.classify_decision("p", "r", Some(&root), &req);
    assert_eq!(d.action.primary.action_id, "fs.write.outside");
    assert!(!policy.allows(Some(&root), &req));
    // The same edit with only its in-folder diff runs.
    let mut one = tool.clone();
    one["content"] = json!([{"type": "diff", "path": in_folder, "oldText": "a", "newText": "b"}]);
    let req = crate::driver::ApprovalRequest {
        input: acp_tool_input(&one),
        ..req
    };
    assert!(policy.allows(Some(&root), &req));
}

#[test]
fn acp_updates_collect_text_from_chunks_arrays_and_complete_messages_without_duplicating() {
    // 1. Streaming chunks with object, array, string content, and top-level text; a trailing
    //    `agent_message` is not duplicated once chunks were streamed.
    let sink = Arc::new(CollectingSink::new());
    let exec = TurnExecutionContext::new(sink.clone());
    let mut turn = AcpTurn {
        session_id: "s-1".into(),
        ..Default::default()
    };
    for update in [
        json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "{\"verdict\":"}}),
        json!({"sessionUpdate": "agent_message_chunk", "content": [{"type": "thought", "text": "hidden"}, {"type": "text", "text": "\"approve\""}]}),
        json!({"sessionUpdate": "agent_message_chunk", "content": ",\"issues\":"}),
        json!({"sessionUpdate": "agent_message_chunk", "text": "[]}"}),
        json!({"sessionUpdate": "agent_message", "content": {"type": "text", "text": "{\"verdict\":\"approve\",\"issues\":[]}"}}),
    ] {
        turn.on_update(&json!({"sessionId": "s-1", "update": update}), &exec);
    }
    assert_eq!(turn.output, "{\"verdict\":\"approve\",\"issues\":[]}");

    // 2. When an agent emits only a complete `agent_message` (no chunks), its text is captured.
    let sink2 = Arc::new(CollectingSink::new());
    let exec2 = TurnExecutionContext::new(sink2.clone());
    let mut turn2 = AcpTurn {
        session_id: "s-2".into(),
        ..Default::default()
    };
    turn2.on_update(
        &json!({
            "sessionId": "s-2",
            "update": {
                "sessionUpdate": "agent_message",
                "content": [{"type": "text", "text": "{\"ok\": true}"}]
            }
        }),
        &exec2,
    );
    assert_eq!(turn2.output, "{\"ok\": true}");

    // 3. Fallback text on a `session/prompt` response payload.
    assert_eq!(
        acp_prompt_result_text(&json!({
            "stopReason": "end_turn",
            "content": [{"type": "text", "text": "{\"ok\": true}"}]
        }))
        .as_deref(),
        Some("{\"ok\": true}")
    );
    assert_eq!(
        acp_prompt_result_text(&json!({
            "stopReason": "end_turn",
            "output": "final answer"
        }))
        .as_deref(),
        Some("final answer")
    );
}

#[test]
fn antigravity_unpinned_high_default_prefers_listed_lighter_sibling() {
    let opened = json!({
        "sessionId": "s-1",
        "models": {
            "currentModelId": "gemini-4-neon-high",
            "availableModels": [
                {"modelId": "gemini-4-neon-high"},
                {"modelId": "gemini-4-neon-medium"},
                {"modelId": "gemini-4-neon-low"}
            ]
        }
    });
    assert_eq!(
        antigravity_default_lighter_tier(&opened, &[]).as_deref(),
        Some("gemini-4-neon-low")
    );

    // Falls back to `-medium` when `-low` is absent (also via ACP configOptions and `-xhigh`).
    let opened_cfg = json!({
        "sessionId": "s-2",
        "configOptions": [{
            "id": "model",
            "category": "model",
            "type": "select",
            "currentValue": "gemini-4-neon-xhigh",
            "options": [
                {"value": "gemini-4-neon-xhigh"},
                {"value": "gemini-4-neon-medium"}
            ]
        }]
    });
    assert_eq!(
        antigravity_default_lighter_tier(&opened_cfg, &[]).as_deref(),
        Some("gemini-4-neon-medium")
    );

    // Falls back to instance catalog when session reply only carries currentModelId.
    let minimal = json!({"models": {"currentModelId": "gemini-4-neon-high"}});
    assert_eq!(
        antigravity_default_lighter_tier(&minimal, &["gemini-4-neon-medium".into()]).as_deref(),
        Some("gemini-4-neon-medium")
    );
    // Does not invent a model when no lighter sibling is advertised.
    assert_eq!(antigravity_default_lighter_tier(&minimal, &[]), None);
    // Leaves non-high defaults alone.
    let medium = json!({"models": {"currentModelId": "gemini-4-neon-medium"}});
    assert_eq!(
        antigravity_default_lighter_tier(&medium, &["gemini-4-neon-low".into()]),
        None
    );
}
