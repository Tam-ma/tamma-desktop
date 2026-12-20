//! The headless browser on this computer, driven over its debugging pipe: it answers, carries a
//! large reply intact, and opens no debugging port (Chrome announces a port in its profile's
//! `DevToolsActivePort` file; with the pipe there is none, so nothing else can connect).
//!
//! Skips without a Chromium-based browser, unless `TAMMA_REQUIRE_HEADLESS_CHROME=1` (CI).

#![allow(clippy::unwrap_used)]

mod chrome_test_group;

use chrome_test_group::{assert_in_chrome_test_group, chrome_test_group_error, CHROME_TEST_GROUP};
use serde_json::json;
use tamma_computer_use::browser::backend::TabTarget;
use tamma_computer_use::browser::{
    find_chromium_binary, BrowserBackend, HeadlessChromiumBackend, ProfileHandle, ProfileKind,
};

#[test]
fn the_headless_browser_answers_over_its_pipe_and_opens_no_port() {
    assert_in_chrome_test_group();
    let Some(bin) = find_chromium_binary() else {
        assert!(
            std::env::var("TAMMA_REQUIRE_HEADLESS_CHROME").as_deref() != Ok("1"),
            "no Chromium-based browser on a machine that requires one"
        );
        eprintln!("skipped: no Chromium-based browser on this machine");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let profile = ProfileHandle {
        profile_id: "pipe-test".into(),
        kind: ProfileKind::Ephemeral,
        dir: dir.path().join("profile"),
        open_id: "pipe-test".into(),
    };
    std::fs::create_dir_all(&profile.dir).unwrap();
    let backend = HeadlessChromiumBackend::with_binary(Some(bin));
    let tab = backend.open_tab(TabTarget::Profile(&profile)).unwrap();
    assert_eq!(backend.evaluate_json(&tab, "6 * 7").unwrap(), json!(42));
    // Several megabytes in one reply: read in many pieces, delivered as one message.
    let big = backend
        .evaluate_json(&tab, "'x'.repeat(3 * 1024 * 1024)")
        .unwrap();
    assert_eq!(big.as_str().map(str::len), Some(3 * 1024 * 1024));
    assert!(
        !profile.dir.join("DevToolsActivePort").exists(),
        "the browser opened a debugging port"
    );
    backend.close_tab(&tab);
    assert!(backend.evaluate_json(&tab, "1").is_err());
}

#[test]
fn a_chrome_test_outside_the_chrome_test_group_is_an_error() {
    // Plain `cargo test` sets no group; nextest sets the group the filter put the test in.
    assert_eq!(chrome_test_group_error(None), None);
    assert_eq!(chrome_test_group_error(Some(CHROME_TEST_GROUP)), None);
    let error = chrome_test_group_error(Some("@global")).unwrap();
    assert!(error.contains("\"@global\""), "{error}");
    assert!(error.contains(".config/nextest.toml"), "{error}");
}
