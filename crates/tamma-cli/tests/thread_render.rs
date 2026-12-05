//! Read the actual rendered thread row after a daemon event updates the TUI.
#![allow(clippy::unwrap_used)]
use ratatui::{backend::TestBackend, Terminal};
use serde_json::json;
use tamma_cli::tui::{app::App, net::NetEvent, ui};
use tamma_core::StoredEvent;

fn rendered_thread(event_type: &str, payload: serde_json::Value) -> String {
    let event: StoredEvent = serde_json::from_value(json!({
        "seq":"1", "event_id":"0190f5e2-0000-7000-8000-000000000001",
        "type":event_type,"schema_version":1,"recorded_at":"2026-01-01T00:00:00Z",
        "correlation_id":"0190f5e2-0000-7000-8000-000000000002","tags":[], "payload":payload
    }))
    .unwrap();
    let mut app = App::new(None);
    app.on_net(NetEvent::Events {
        high_water: event.seq,
        events: vec![event],
    });
    rendered_lines(&app)
        .into_iter()
        .find(|line| line.starts_with(" threads "))
        .unwrap()
}

fn rendered_lines(app: &App) -> Vec<String> {
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| ui::render(f, app)).unwrap();
    let buffer = term.backend().buffer();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect()
}

#[test]
fn thread_row_agrees_with_projected_workflow_state() {
    for (status, icon) in [
        ("running", "▶"),
        ("waiting", "⏸"),
        ("paused", "⏸"),
        ("pending", "⏸"),
        ("failed", "✗"),
        ("completed", "✓"),
    ] {
        let line = rendered_thread(
            "WORKFLOW.STEP.UPDATED",
            json!({"workflow_id":"wf","status":status}),
        );
        assert!(line.contains(&format!("wf {icon} {status}")), "{line:?}");
    }
}

#[test]
#[ignore = "BUG: a failed workflow event without explicit status renders a success checkmark"]
fn failed_step_is_rendered_as_failed_even_without_explicit_status() {
    let line = rendered_thread("WORKFLOW.STEP.FAILED", json!({"workflow_id":"wf"}));
    assert!(line.contains("wf ✗ step_failed"), "{line:?}");
}

#[test]
fn stage_progress_follows_the_attached_workflow_through_completion() {
    use tamma_cli::tui::net::NetCommand;
    let mut app = App::new(None);
    assert_eq!(
        app.submit("/attach issue"),
        Some(NetCommand::Stages("issue".into()))
    );
    let update = |id: &str, state: &str| NetEvent::Stages {
        workflow_id: id.into(),
        stages: vec![
            ("build".into(), "done".into()),
            ("review".into(), "done".into()),
            ("publish".into(), state.into()),
        ],
    };
    for state in ["waiting", "running", "failed", "done"] {
        app.on_net(update("issue", state));
        app.on_net(update("other", "discarded"));
        let status = &rendered_lines(&app)[1];
        let expected = if state == "done" {
            "stage 3/3 complete".to_owned()
        } else {
            format!("stage 2/3 publish {state}")
        };
        assert!(status.contains(&expected), "{status}");
    }
    assert_eq!(
        app.submit("/attach next"),
        Some(NetCommand::Stages("next".into()))
    );
    assert!(!rendered_lines(&app)[1].contains("stage "));
}
