use super::*;
use crate::driver::CollectingSink;

#[test]
fn completed_tools_emit_one_result_with_the_wire_status_and_output() {
    let rows = [
        (
            json!({"type":"commandExecution","exitCode":2,"aggregatedOutput":"incomplete"}),
            "shell",
            "incomplete",
            true,
        ),
        (
            json!({"type":"fileChange","changes":[{"path":"one"}, {}, {"path":"two"}]}),
            "apply_patch",
            "one\ntwo",
            false,
        ),
        (
            json!({"type":"mcpToolCall","server":"test","tool":"echo","result":{"content":[{"text":"A"},{"v":2}]}}),
            "mcp:test/echo",
            "A\n{\"v\":2}",
            false,
        ),
        (
            json!({"type":"mcpToolCall","error":{"message":"fixture failure"}}),
            "mcp:?/?",
            "fixture failure",
            true,
        ),
        (
            json!({"type":"mcpToolCall","error":{"code":5}}),
            "mcp:?/?",
            "{\"code\":5}",
            true,
        ),
        (
            json!({"type":"dynamicToolCall","status":"declined"}),
            "dynamic_tool",
            "declined",
            true,
        ),
        (
            json!({"type":"webSearch","result":"found"}),
            "webSearch",
            "found",
            false,
        ),
        (
            json!({"type":"imageView","result":null}),
            "imageView",
            "",
            false,
        ),
        (
            json!({"type":"collabAgentToolCall","result":123}),
            "collabAgentToolCall",
            "123",
            false,
        ),
    ];
    for (mut item, name, expected, failed) in rows {
        item["id"] = json!("tool-1");
        let sink = Arc::new(CollectingSink::new());
        let exec = TurnExecutionContext::new(sink.clone());
        let mut turn = CodexTurn::default();
        for _ in 0..2 {
            turn.on_notification("item/completed", &json!({"item":item}), &exec);
        }
        let events = sink.events();
        assert!(
            matches!(&events[..], [TurnEvent::ToolCallStarted{call_id,name:n,..}, TurnEvent::ToolCallCompleted{call_id:c,output,is_error,..}] if call_id=="tool-1" && c==call_id && n==name && output==expected && *is_error==failed),
            "{events:?}"
        );
    }
}

#[test]
fn a_retryable_error_never_becomes_the_next_turns_failure_detail() {
    for (retrying, expected) in [(true, "the Codex turn failed"), (false, "fixture problem")] {
        let mut turn = CodexTurn::default();
        let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
        turn.on_notification(
            "error",
            &json!({"willRetry":retrying,"error":{"message":"fixture problem"}}),
            &exec,
        );
        for (method, params) in [
            ("turn/failed", json!({})),
            (
                "turn/completed",
                json!({"turn":{"status":"failed","error":{"additionalDetails":"details"}}}),
            ),
        ] {
            let Step::Done(Err(error)) = turn.on_notification(method, &params, &exec) else {
                panic!("expected failure")
            };
            assert!(error.message.contains(expected), "{error}");
            assert_eq!(
                error.message.contains("details"),
                method == "turn/completed"
            );
        }
    }
}

#[test]
fn launch_identity_tracks_the_process_inputs_without_exposing_environment_values() {
    let launch = RpcLaunch {
        program: "fixture".into(),
        args: vec!["rpc".into()],
        env: BTreeMap::from([("PROFILE".into(), "private-fixture-value".into())]),
        cwd: PathBuf::from("fixture-work"),
        agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
    };
    let mut other = launch.clone();
    other.agent_pids = tamma_core::agent_pids::AgentPidRegistry::new();
    assert_eq!(launch, other);
    assert_eq!(launch.fingerprint(), other.fingerprint());
    for different in [
        RpcLaunch {
            program: "another".into(),
            ..launch.clone()
        },
        RpcLaunch {
            cwd: "another".into(),
            ..launch.clone()
        },
        RpcLaunch {
            args: vec!["other".into()],
            ..launch.clone()
        },
        RpcLaunch {
            env: BTreeMap::new(),
            ..launch.clone()
        },
    ] {
        assert_ne!(launch, different);
        assert_ne!(launch.fingerprint(), different.fingerprint());
    }
    let diagnostic = format!("{launch:?}");
    assert!(diagnostic.contains("PROFILE"));
    assert!(!diagnostic.contains("private-fixture-value"));
}
