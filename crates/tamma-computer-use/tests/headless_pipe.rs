//! The headless browser on this computer, driven over its debugging pipe: it answers, carries a
//! large reply intact, and opens no debugging port (Chrome announces a port in its profile's
//! `DevToolsActivePort` file; with the pipe there is none, so nothing else can connect).
//!
//! Skips without a Chromium-based browser, unless `TAMMA_REQUIRE_HEADLESS_CHROME=1` (CI).

#![allow(clippy::unwrap_used)]

use serde_json::json;
use tamma_computer_use::browser::backend::TabTarget;
use tamma_computer_use::browser::{
    find_chromium_binary, BrowserBackend, HeadlessChromiumBackend, ProfileHandle, ProfileKind,
};

#[test]
fn the_headless_browser_answers_over_its_pipe_and_opens_no_port() {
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
