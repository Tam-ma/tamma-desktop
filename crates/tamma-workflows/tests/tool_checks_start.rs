//! #1008: a run's `tool_checks.on_time_out` is checked when the run starts and kept in its
//! params; a step's tool call whose check ran out of time reads it there.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::Harness;
use serde_json::json;
use std::sync::Arc;
use tamma_workflows::tool_checks::{on_time_out, OnTimeOut};

fn start(tool_checks: Option<serde_json::Value>) -> Result<OnTimeOut, String> {
    let h = Harness::new();
    let wf = h.open();
    wf.set_kicker(Arc::new(|_| {}));
    let mut request = json!({"definition_id": "adl.plan", "wait": false});
    if let Some(value) = tool_checks {
        request["tool_checks"] = value;
    }
    let started = wf
        .workflow_start(request, "local:test")
        .map_err(|e| e.to_string())?;
    let row = wf
        .workflow_row(started["workflow_id"].as_str().unwrap())
        .unwrap();
    Ok(on_time_out(Some(&row)))
}

#[test]
fn a_run_that_sets_nothing_refuses() {
    assert_eq!(start(None).unwrap(), OnTimeOut::Refuse);
    assert_eq!(start(Some(json!({}))).unwrap(), OnTimeOut::Refuse);
    assert_eq!(on_time_out(None), OnTimeOut::Refuse);
}

#[test]
fn each_choice_is_kept_for_the_run() {
    for (value, expected) in [
        ("refuse", OnTimeOut::Refuse),
        ("retry", OnTimeOut::Retry),
        ("hold", OnTimeOut::Hold),
    ] {
        assert_eq!(
            start(Some(json!({"on_time_out": value}))).unwrap(),
            expected,
            "{value}"
        );
    }
}

#[test]
fn an_unknown_choice_or_field_is_refused_at_start() {
    let err = start(Some(json!({"on_time_out": "sometimes"}))).unwrap_err();
    assert!(
        err.contains("sometimes") && err.contains("retry"),
        "the error does not name the value and the choices: {err}"
    );
    let err = start(Some(json!({"on_time_out": "retry", "tries": 3}))).unwrap_err();
    assert!(
        err.contains("tries"),
        "the error does not name the field: {err}"
    );
}
