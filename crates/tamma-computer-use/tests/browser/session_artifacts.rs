use super::*;

#[test]
fn headless_artifacts_and_failed_capture_follow_the_same_session() {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeBrowserBackend::new(BackendKind::HeadlessChromium);
    let rt = runtime(
        dir.path(),
        &ManualClock::new(0),
        std::slice::from_ref(&fake),
    );
    let url = "https://fixture.invalid";
    fake.set_fail_open_tab(Some(tamma_computer_use::CuError::unavailable(
        "fixture unavailable",
    )));
    assert!(rt.browser.open_headless_session("t", None).is_err());
    assert_eq!(rt.counts().total_active(), 0);
    fake.set_fail_open_tab(None);
    let session = rt
        .browser
        .open_headless_session("t", Some(url.into()))
        .unwrap();
    let sid = &session.session_id;
    assert_eq!(fake.navigated_urls(), [url]);
    let params = json!({"thread_id":"t","session_id":sid});
    assert_eq!(
        call(&rt, "browser.session.get", params.clone()).unwrap()["url"],
        url
    );
    let profiles = call(&rt, "browser.profile.list", json!({})).unwrap();
    assert!(!profiles["profiles"].as_array().unwrap().is_empty());
    fake.set_visual_audit(json!({"title":"Fixture","contrast_measured_count":4}));
    assert_eq!(
        rt.browser
            .visual_audit("t", sid)
            .unwrap()
            .contrast_measured_count,
        4
    );
    fake.set_page_text("Ready");
    assert_eq!(
        rt.browser
            .evaluate_headless_json("t", sid, "document.body.innerText")
            .unwrap(),
        "Ready"
    );
    fake.set_console(vec![
        tamma_computer_use::browser::backend::ConsoleEntry {
            level: "error".into(),
            text: "Failed to load resource: the server responded with a status of 404 (Not Found)"
                .into(),
            url: Some(
                "https://alice:pw@fixture.invalid/missing.js?token=sec-1&v=2#access_token=sec-2"
                    .into(),
            ),
            request_id: None,
        },
        tamma_computer_use::browser::backend::ConsoleEntry {
            level: "warning".into(),
            text: "plain warning".into(),
            url: None,
            request_id: None,
        },
    ]);
    assert_eq!(
        call(&rt, "browser.console", params.clone()).unwrap()["entries"],
        json!([
            {
                "level": "error",
                "text": "Failed to load resource: the server responded with a status of 404 (Not Found)",
                "url": "https://fixture.invalid/missing.js?token=[REDACTED]&v=2#access_token=[REDACTED]"
            },
            {
                "level": "warning",
                "text": "plain warning"
            }
        ])
    );
    fake.set_console(vec![]);
    assert_eq!(
        call(&rt, "browser.console", params.clone()).unwrap()["entries"],
        json!([])
    );
    let shot = rt.browser.capture_screenshot("t", sid).unwrap();
    assert_eq!(
        shot.info.digest,
        hex::encode(Sha256::digest(&shot.png_bytes))
    );
    assert_eq!(shot.info.bytes, shot.png_bytes.len());
    assert_eq!(
        call(&rt, "browser.screenshot", params).unwrap()["delivery"],
        "media_stream"
    );
    fake.set_fail_screenshot(true);
    assert!(rt.browser.capture_screenshot("t", sid).is_err());
    rt.browser.close_session("t", sid).unwrap();
    assert_eq!(rt.counts().total_active(), 0);
}

#[test]
fn form_changes_are_visible_in_the_next_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeBrowserBackend::new(BackendKind::WryChild);
    let rt = runtime(
        dir.path(),
        &ManualClock::new(0),
        std::slice::from_ref(&fake),
    );
    let s = call(&rt, "browser.session.open", json!({"thread_id":"t"})).unwrap();
    let params = json!({"thread_id":"t","session_id":s["session_id"]});
    let snap = || call(&rt, "browser.snapshot", params.clone()).unwrap();
    let reference = |name: &str| {
        snap()["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["name"] == name)
            .unwrap()["ref"]
            .clone()
    };
    let mut select = params.clone();
    select["ref"] = reference("Plan");
    select["value"] = json!("basic");
    call(&rt, "browser.select", select).unwrap();
    assert!(snap()["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n["name"] == "Plan" && n["value"] == "basic"));
    let mut typed = params.clone();
    typed["ref"] = reference("Email");
    typed["text"] = json!("fixture");
    call(&rt, "browser.type", typed).unwrap();
    assert_eq!(fake.typed_value("tab-1", "n2").as_deref(), Some("fixture"));
    let mut click = params.clone();
    click["ref"] = reference("Sign in");
    call(&rt, "browser.click", click).unwrap();
    assert_eq!(fake.clicks(), 1);
    let r = call(
        &rt,
        "browser.reading_room.open",
        json!({"artifact_id":"doc"}),
    )
    .unwrap();
    let id = json!({"reader_id":r["reader_id"]});
    assert_eq!(
        call(&rt, "browser.reading_room.close", id.clone()).unwrap()["closed"],
        true
    );
    assert!(call(&rt, "browser.reading_room.cookies", id).is_err());
}
