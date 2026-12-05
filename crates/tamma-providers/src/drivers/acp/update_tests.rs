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
