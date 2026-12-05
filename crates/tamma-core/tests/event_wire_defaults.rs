#![allow(clippy::unwrap_used)]
use serde_json::json;
use tamma_core::{NewEvent, Seq};

#[test]
fn a_legacy_event_validates_and_publishes_its_default_schema() {
    let wire = json!({"type":"TASK.CREATE.COMPLETED", "payload":{"name":"example"}});
    let mut event: NewEvent = serde_json::from_value(wire.clone()).unwrap();
    event.validate().unwrap();
    let envelope = serde_json::to_value(event).unwrap();
    assert_eq!(envelope["schema_version"], 1);
    assert_eq!(envelope["type"], wire["type"]);
    assert_eq!(envelope["payload"], wire["payload"]);
    assert_eq!(envelope["tags"], json!([]));
}

#[test]
fn cursor_errors_explain_the_wire_format_and_large_cursors_round_trip_exactly() {
    for invalid in [json!([]), json!({}), json!(0.25), json!(false)] {
        let error = serde_json::from_value::<Seq>(invalid).unwrap_err();
        assert!(error
            .to_string()
            .contains("non-negative decimal sequence number string"));
    }
    for wire in [json!(i64::MAX), json!(i64::MAX.to_string())] {
        let seq: Seq = serde_json::from_value(wire).unwrap();
        assert_eq!(seq.as_sql(), i64::MAX);
        assert_eq!(
            serde_json::to_value(seq).unwrap(),
            json!(i64::MAX.to_string())
        );
    }
}
