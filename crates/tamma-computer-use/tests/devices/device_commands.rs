use super::*;

#[test]
fn device_commands_use_pinned_geometry_capture_and_link_latency() {
    let fake = FakeDeviceBackend::new("fixture", "local", Platform::Android);
    fake.add_device("one", "Demo", 100, 200);
    fake.set_link_latency(17);
    let (rt, _dir) = rt_with(vec![Arc::new(fake.clone())], &ManualClock::new(0));
    let s = call(
        &rt,
        "device.session.open",
        json!({"backend":"fixture","thread_id":"t","device_id":"one"}),
    )
    .unwrap();
    let params = json!({"thread_id":"t","session_id":s["session_id"]});
    let snap = call(&rt, "device.session.snapshot", params.clone()).unwrap();
    let mut swipe = params.clone();
    let point = |x, y| json!({"x":x,"y":y,"pane_width":50,"pane_height":100,"geometry_generation":snap["geometry"]["generation"]});
    swipe["from"] = point(5, 10);
    swipe["to"] = point(40, 80);
    call(&rt, "device.session.swipe", swipe).unwrap();
    assert_eq!(
        fake.inputs(),
        [FakeInput::Swipe("one".into(), (10, 20), (80, 160))]
    );
    let mut text = params.clone();
    text["text"] = json!("hé");
    call(&rt, "device.session.type", text).unwrap();
    assert_eq!(
        fake.inputs().last(),
        Some(&FakeInput::Type("one".into(), 2))
    );
    let shot = call(&rt, "device.session.screenshot", params.clone()).unwrap();
    assert_eq!(shot["screenshot"]["bytes"], 20000);
    assert_eq!(
        call(&rt, "device.session.report", params.clone()).unwrap()["link_latency_ms"],
        17
    );
    let mut record = params;
    record["on"] = json!(true);
    assert_eq!(
        call(&rt, "device.session.recording", record.clone())
            .unwrap_err()
            .code,
        codes::RECORDING_CONSENT
    );
    record["consent"] = json!(true);
    record["visible_indicator"] = json!(true);
    assert_eq!(
        call(&rt, "device.session.recording", record).unwrap()["recording"],
        true
    );
}

#[test]
fn invalid_device_targets_are_refused_before_any_input_is_delivered() {
    let fake = FakeDeviceBackend::new("fixture", "local", Platform::Android);
    fake.add_device("two", "Two", 100, 100);
    fake.add_device("one", "One", 100, 100);
    use tamma_computer_use::device::DeviceBackend;
    assert_eq!(
        fake.list()
            .unwrap()
            .iter()
            .map(|d| d.device_id.as_str())
            .collect::<Vec<_>>(),
        ["one", "two"]
    );
    assert!(fake.open("absent").is_err());
    let (rt, _) = rt_with(vec![Arc::new(fake.clone())], &ManualClock::new(0));
    let r = call(
        &rt,
        "device.session.open",
        json!({"thread_id":"t","backend":"missing","device_id":"one"}),
    )
    .unwrap_err();
    assert_eq!(r.kind, tamma_computer_use::ErrorKind::NotFound);
    let session = call(
        &rt,
        "device.session.open",
        json!({"thread_id":"t","backend":"fixture","device_id":"one"}),
    )
    .unwrap();
    let sid = &session["session_id"];
    let snap = call(
        &rt,
        "device.session.snapshot",
        json!({"thread_id":"t","session_id":sid}),
    )
    .unwrap();
    for target in [
        json!({"ref":"dev-ref=bad"}),
        json!({"x":999,"y":0,"pane_width":100,"pane_height":100,"geometry_generation":snap["geometry"]["generation"]}),
    ] {
        let denied = call(
            &rt,
            "device.session.tap",
            json!({"thread_id":"t","session_id":sid,"target":target}),
        )
        .unwrap_err();
        assert_eq!(denied.kind, tamma_computer_use::ErrorKind::Invalid);
    }
    assert!(fake.inputs().is_empty());
}
