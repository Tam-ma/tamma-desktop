use super::*;
use tamma_computer_use::computer::backend::InputEvent;

#[test]
fn semantic_and_frame_targets_deliver_bounded_scrolls_and_normalized_chords() {
    let f = fixture();
    let lease=f.call("computer_use.lease.acquire",json!({"thread_id":"t","window_id":1,"allowed_actions":["inspect","capture","pointer","scroll","key"],"approved_by_human":true})).unwrap();
    let params = json!({"thread_id":"t","lease_id":lease["lease_id"]});
    let snap = f.call("computer_use.snapshot", params.clone()).unwrap();
    let frame = f.call("computer_use.capture", params.clone()).unwrap();
    let semantic = json!({"ref":snap["elements"][0]["ref"]});
    let pixel = json!({"x":35,"y":20,"frame_seq":frame["frame"]["seq"]});
    let act = |kind: &str, target: Value, value: Option<&str>| {
        let mut req = params.clone();
        req["kind"] = json!(kind);
        req["target"] = target;
        req["value"] = json!(value);
        f.call("computer_use.act", req)
    };
    for (target, amount, expected) in [
        (semantic.clone(), None, -3),
        (pixel.clone(), Some("-999"), -50),
        (semantic.clone(), Some("51"), 50),
        (pixel.clone(), Some("bad"), -3),
    ] {
        act("scroll", target, amount).unwrap();
        assert_eq!(
            f.desktop.effects().last(),
            Some(&FakeEffect::Inject(
                1,
                InputEvent::Scroll {
                    dx: 0,
                    dy: expected
                }
            ))
        );
    }
    act("pointer", semantic.clone(), None).unwrap();
    assert_eq!(
        f.desktop.effects().last(),
        Some(&FakeEffect::Inject(1, InputEvent::Click { x: 110, y: 25 }))
    );
    act("key", json!({}), Some(" Shift + Alt + A ")).unwrap();
    assert_eq!(
        f.desktop.effects().last(),
        Some(&FakeEffect::Inject(
            1,
            InputEvent::Key {
                key: "a".into(),
                modifiers: vec!["shift".into(), "alt".into()]
            }
        ))
    );
    let count = f.desktop.effects().len();
    for (kind, target, value) in [
        ("key", json!({}), None),
        ("key", json!({}), Some("shift+")),
        ("key", semantic, Some("a")),
        ("key", pixel, Some("a")),
    ] {
        assert_eq!(act(kind, target, value).unwrap_err().code, codes::INVALID);
    }
    assert_eq!(f.desktop.effects().len(), count);
}
