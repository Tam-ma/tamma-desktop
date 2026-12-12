//! D11-1 broker behavior: profile continuity and isolation, ref expiry, redaction, external
//! grants and honest capability reporting.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::json;
use tamma_computer_use::browser::{BackendKind, FakeBrowserBackend};
use tamma_computer_use::{
    codes, memory_sink, Backends, CallContext, ManualClock, NativeRuntime, RuntimeConfig,
};

fn runtime(
    dir: &std::path::Path,
    clock: &ManualClock,
    fakes: &[FakeBrowserBackend],
) -> NativeRuntime {
    let mut cfg = RuntimeConfig::new(dir.to_owned());
    let mut b = Backends::platform_default();
    b.browser = fakes.iter().map(|f| Arc::new(f.clone()) as _).collect();
    cfg.backends = b;
    cfg.clock = Arc::new(clock.clone());
    NativeRuntime::open(cfg, memory_sink().0).unwrap()
}

fn call(
    rt: &NativeRuntime,
    m: &str,
    p: serde_json::Value,
) -> Result<serde_json::Value, tamma_computer_use::CuError> {
    rt.dispatch(m, &p, &CallContext::human(""))
}

#[test]
fn profiles_persist_isolate_and_ephemeral_cleans_up() {
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(0);
    let wry = FakeBrowserBackend::new(BackendKind::WryChild);
    let rt = runtime(dir.path(), &clock, std::slice::from_ref(&wry));
    let t = json!("thread-a");
    let open = |profile: &str| {
        call(
            &rt,
            "browser.session.open",
            json!({"thread_id": t, "profile": profile, "url": "https://app.test/login"}),
        )
        .unwrap()["session_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let d = open("default");
    let w = open("work");
    let snap = call(
        &rt,
        "browser.snapshot",
        json!({"thread_id": t, "session_id": d}),
    )
    .unwrap();
    let sign_in = snap["nodes"][0]["ref"].as_str().unwrap().to_owned();
    call(
        &rt,
        "browser.click",
        json!({"thread_id": t, "session_id": d, "ref": sign_in}),
    )
    .unwrap();
    let cookies = |sid: &str| {
        call(
            &rt,
            "browser.cookies",
            json!({"thread_id": t, "session_id": sid}),
        )
        .unwrap()["cookies"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(cookies(&d), 1);
    assert_eq!(cookies(&w), 0, "work never sees default's session");

    // Ephemeral starts clean and its directory is removed on close.
    let e = open("ephemeral");
    assert_eq!(cookies(&e), 0);
    let eph_root = dir.path().join("browser-profiles/.ephemeral");
    assert_eq!(std::fs::read_dir(&eph_root).unwrap().count(), 1);
    let closed = call(
        &rt,
        "browser.session.close",
        json!({"thread_id": t, "session_id": e}),
    )
    .unwrap();
    assert_eq!(closed["ephemeral_cleaned"], true);
    assert_eq!(std::fs::read_dir(&eph_root).unwrap().count(), 0);

    // Deleting an open profile is refused.
    let err = call(
        &rt,
        "browser.profile.delete",
        json!({"profile_id": "default"}),
    )
    .unwrap_err();
    assert_eq!(err.code, codes::PROFILE_IN_USE);
    drop(rt);

    // Restart: default keeps its session, work stays clean.
    let rt = runtime(
        dir.path(),
        &clock,
        &[FakeBrowserBackend::new(BackendKind::WryChild)],
    );
    let reopen = |profile: &str| {
        call(
            &rt,
            "browser.session.open",
            json!({"thread_id": t, "profile": profile, "url": "https://app.test/home"}),
        )
        .unwrap()["session_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let d2 = reopen("default");
    let w2 = reopen("work");
    let c = |sid: &str| {
        call(
            &rt,
            "browser.cookies",
            json!({"thread_id": t, "session_id": sid}),
        )
        .unwrap()["cookies"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(c(&d2), 1);
    assert_eq!(c(&w2), 0);

    // Reading Room: opaque origin, zero cookies, never a profile.
    let reader = call(
        &rt,
        "browser.reading_room.open",
        json!({"artifact_id": "art-1"}),
    )
    .unwrap();
    assert_eq!(reader["origin"], "null");
    assert_eq!(reader["persistent"], false);
    let rid = reader["reader_id"].as_str().unwrap();
    assert_eq!(
        call(
            &rt,
            "browser.reading_room.cookies",
            json!({"reader_id": rid})
        )
        .unwrap()["cookies"],
        0
    );
    for op in [
        "read_cookies",
        "open_profile",
        "privileged_ipc",
        "native_bridge",
    ] {
        let e = call(
            &rt,
            "browser.reading_room.attempt",
            json!({"reader_id": rid, "op": op}),
        )
        .unwrap_err();
        assert_eq!(e.code, codes::READING_ROOM_ISOLATED);
    }
    let e = call(
        &rt,
        "browser.session.open",
        json!({"thread_id": t, "profile": "reading-room"}),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::READING_ROOM_ISOLATED);
    let e = call(
        &rt,
        "browser.session.open",
        json!({"thread_id": t, "profile": "../escape"}),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::PROFILE_INVALID);
}

#[test]
fn refs_expire_on_navigation_and_replacement_and_telemetry_is_redacted() {
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(0);
    let wry = FakeBrowserBackend::new(BackendKind::WryChild);
    let rt = runtime(dir.path(), &clock, std::slice::from_ref(&wry));
    let t = "thread-a";
    let s = call(
        &rt,
        "browser.session.open",
        json!({"thread_id": t, "url": "https://user:pw@app.test/?code=1"}),
    )
    .unwrap();
    assert_eq!(s["url"], "https://app.test/?code=[REDACTED]");
    let sid = s["session_id"].as_str().unwrap().to_owned();
    let snap = call(
        &rt,
        "browser.snapshot",
        json!({"thread_id": t, "session_id": sid}),
    )
    .unwrap();
    let masked = &snap["nodes"][2];
    assert_eq!(masked["sensitive"], true);
    let email_ref = snap["nodes"][1]["ref"].as_str().unwrap().to_owned();
    let masked_ref = masked["ref"].as_str().unwrap().to_owned();
    call(
        &rt,
        "browser.type",
        json!({"thread_id": t, "session_id": sid, "ref": masked_ref, "text": "typed-value"}),
    )
    .unwrap();
    let snap2 = call(
        &rt,
        "browser.snapshot",
        json!({"thread_id": t, "session_id": sid}),
    )
    .unwrap();
    assert_eq!(snap2["nodes"][2]["value"], "[REDACTED]");

    // Document replacement expires the refs atomically.
    let tab = "tab-1";
    wry.replace_document(tab);
    let e = call(
        &rt,
        "browser.click",
        json!({"thread_id": t, "session_id": sid, "ref": email_ref}),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::STALE_REF);
    // Navigation too.
    let snap3 = call(
        &rt,
        "browser.snapshot",
        json!({"thread_id": t, "session_id": sid}),
    )
    .unwrap();
    let r3 = snap3["nodes"][0]["ref"].as_str().unwrap().to_owned();
    call(
        &rt,
        "browser.navigate",
        json!({"thread_id": t, "session_id": sid, "url": "https://app.test/next"}),
    )
    .unwrap();
    assert_eq!(
        call(
            &rt,
            "browser.click",
            json!({"thread_id": t, "session_id": sid, "ref": r3})
        )
        .unwrap_err()
        .code,
        codes::STALE_REF
    );

    // Filtered, redacted logs.
    let net = call(
        &rt,
        "browser.network",
        json!({"thread_id": t, "session_id": sid, "url_contains": "/api/"}),
    )
    .unwrap();
    let entries = net["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries[0]["url"]
        .as_str()
        .unwrap()
        .contains("access_token=[REDACTED]"));
    assert_eq!(entries[0]["request_headers"][0][1], "[REDACTED]");
    let errors = call(
        &rt,
        "browser.console",
        json!({"thread_id": t, "session_id": sid, "level": "error"}),
    )
    .unwrap();
    assert_eq!(errors["entries"].as_array().unwrap().len(), 1);
    assert!(errors["entries"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Bearer [REDACTED]"));

    // Presets, theme, opt-in visible recording.
    call(
        &rt,
        "browser.viewport",
        json!({"thread_id": t, "session_id": sid, "preset": "mobile"}),
    )
    .unwrap();
    call(
        &rt,
        "browser.appearance",
        json!({"thread_id": t, "session_id": sid, "appearance": "dark"}),
    )
    .unwrap();
    let e = call(
        &rt,
        "browser.recording",
        json!({"thread_id": t, "session_id": sid, "on": true}),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::RECORDING_CONSENT);
    call(&rt, "browser.recording", json!({"thread_id": t, "session_id": sid, "on": true, "consent": true, "visible_indicator": true})).unwrap();
    assert!(wry.recording(tab));

    // Another thread cannot use this session.
    let e = call(
        &rt,
        "browser.snapshot",
        json!({"thread_id": "child", "session_id": sid}),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::NOT_CONTROLLER);
}

#[test]
fn external_grant_is_single_tab_and_scope_bound() {
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(0);
    let cdp = FakeBrowserBackend::new(BackendKind::CdpChromium);
    let safari = FakeBrowserBackend::new(BackendKind::SafariWebdriver);
    let rt = runtime(dir.path(), &clock, &[cdp.clone(), safari]);
    let t = "thread-a";
    let caps = call(&rt, "browser.capabilities", json!({})).unwrap();
    let ext = caps["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["backend"] == "extension_tab")
        .unwrap()
        .clone();
    assert_eq!(
        ext["available"], false,
        "unattached backends report honestly"
    );

    let e = call(
        &rt,
        "browser.session.open",
        json!({"thread_id": t, "backend": "cdp_chromium"}),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::GRANT_REQUIRED);
    let e = call(&rt, "browser.external.grant", json!({"thread_id": t, "backend": "cdp_chromium", "endpoint": "http://127.0.0.1:9222", "tab_id": "T1", "origin": "https://app.test", "browser_profile": "default", "approved_by_human": true})).unwrap_err();
    assert_eq!(e.code, codes::DEBUG_PROFILE_REFUSED);
    let g = call(&rt, "browser.external.grant", json!({"thread_id": t, "backend": "cdp_chromium", "endpoint": "http://127.0.0.1:9222", "tab_id": "T1", "origin": "https://app.test", "approved_by_human": true})).unwrap();
    let gid = g["grant_id"].as_str().unwrap();
    assert_eq!(rt.browser.counts().active_grants, 1);
    let unknown = call(
        &rt,
        "browser.session.open",
        json!({"thread_id":t,"backend":"cdp_chromium","grant_id":"unknown"}),
    )
    .unwrap_err();
    assert_eq!(unknown.code, codes::GRANT_REQUIRED);
    cdp.open_tab_external_for_test("T1", "https://app.test/dashboard");
    let s = call(
        &rt,
        "browser.session.open",
        json!({"thread_id": t, "backend": "cdp_chromium", "grant_id": gid}),
    )
    .unwrap();
    let sid = s["session_id"].as_str().unwrap().to_owned();
    call(
        &rt,
        "browser.snapshot",
        json!({"thread_id": t, "session_id": sid}),
    )
    .unwrap();
    // Leaving the origin needs a fresh grant (refused before the tab is touched).
    let e = call(
        &rt,
        "browser.navigate",
        json!({"thread_id": t, "session_id": sid, "url": "https://other.test/"}),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::GRANT_SCOPE_CHANGED);
    let e = call(
        &rt,
        "browser.snapshot",
        json!({"thread_id": t, "session_id": sid}),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::GRANT_SCOPE_CHANGED);

    // A person navigating the tab elsewhere also revokes the grant.
    let g2 = call(&rt, "browser.external.grant", json!({"thread_id": t, "backend": "cdp_chromium", "endpoint": "http://localhost:9222", "tab_id": "T2", "origin": "https://app.test", "approved_by_human": true, "ttl_ms": 1000})).unwrap();
    cdp.open_tab_external_for_test("T2", "https://app.test/a");
    let s2 = call(
        &rt,
        "browser.session.open",
        json!({"thread_id": t, "backend": "cdp_chromium", "grant_id": g2["grant_id"]}),
    )
    .unwrap();
    let sid2 = s2["session_id"].as_str().unwrap().to_owned();
    cdp.external_navigate("T2", "https://evil.test/");
    assert_eq!(
        call(
            &rt,
            "browser.snapshot",
            json!({"thread_id": t, "session_id": sid2})
        )
        .unwrap_err()
        .code,
        codes::GRANT_SCOPE_CHANGED
    );

    // Expiry sweep.
    let g3 = call(&rt, "browser.external.grant", json!({"thread_id": t, "backend": "safari_webdriver", "tab_id": "S1", "origin": "https://app.test", "approved_by_human": true, "ttl_ms": 500})).unwrap();
    assert!(g3["grant_id"].is_string());
    clock.advance(1_000);
    assert_eq!(rt.expired_pending(), 1);
    assert_eq!(rt.sweep_expired().browser_grants_expired, 1);

    // Safari reports its narrower subset honestly.
    let g4 = call(&rt, "browser.external.grant", json!({"thread_id": t, "backend": "safari_webdriver", "tab_id": "S2", "origin": "https://app.test", "approved_by_human": true})).unwrap();
    let s4 = call(
        &rt,
        "browser.session.open",
        json!({"thread_id": t, "backend": "safari_webdriver", "grant_id": g4["grant_id"]}),
    )
    .unwrap();
    let e = call(
        &rt,
        "browser.console",
        json!({"thread_id": t, "session_id": s4["session_id"]}),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::UNSUPPORTED);

    for expected in [true, false] {
        assert_eq!(
            call(
                &rt,
                "browser.external.revoke",
                json!({"grant_id":g4["grant_id"]})
            )
            .unwrap()["revoked"],
            expected
        );
    }
    let pop = call(
        &rt,
        "browser.external.open",
        json!({"url": "https://app.test/x?token=1", "browser": "chrome"}),
    )
    .unwrap();
    assert_eq!(pop["transfers"], "url_only");
    assert_eq!(pop["telemetry_url"], "https://app.test/x?token=[REDACTED]");
}

#[test]
fn headless_sessions_enforce_ephemeral_profile_and_never_open_visible_tab() {
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(0);
    let headless = FakeBrowserBackend::new(BackendKind::HeadlessChromium);
    let rt = runtime(dir.path(), &clock, std::slice::from_ref(&headless));

    // Even if a caller asks for a persistent profile on HeadlessChromium, the broker forces ephemeral.
    let s = call(
        &rt,
        "browser.session.open",
        json!({"thread_id": "t-qa", "backend": "headless_chromium", "profile": "default", "url": "http://127.0.0.1:8080/"}),
    )
    .unwrap();
    assert_eq!(s["backend"], "headless_chromium");
    assert_eq!(s["profile_id"], "ephemeral");
    assert_eq!(s["profile_kind"], "ephemeral");
    assert_eq!(s["capabilities"]["headless"], true);

    let sid = s["session_id"].as_str().unwrap();
    let closed = call(
        &rt,
        "browser.session.close",
        json!({"thread_id": "t-qa", "session_id": sid}),
    )
    .unwrap();
    assert_eq!(closed["ephemeral_cleaned"], true);
}

#[test]
fn open_session_cleans_up_session_and_ephemeral_profile_when_initial_navigate_fails() {
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(0);
    let headless = FakeBrowserBackend::new(BackendKind::HeadlessChromium);
    headless.fail_navigate_on("127.0.0.1:1");
    let rt = runtime(dir.path(), &clock, std::slice::from_ref(&headless));

    let err = rt
        .browser
        .open_headless_session("t-fail", Some("http://127.0.0.1:1/".to_owned()))
        .unwrap_err();
    assert!(err.message.contains("ERR_CONNECTION_REFUSED"), "{err}");
    let counts = rt.browser.counts();
    assert_eq!(
        counts.sessions, 0,
        "failed initial navigate must not leak session"
    );
    assert_eq!(
        counts.open_profiles, 0,
        "failed initial navigate must clean up ephemeral profile"
    );
}

#[test]
fn generic_agent_rpc_cannot_open_headless_chromium_without_governance() {
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(0);

    // 1. Default platform backends do not expose headless Chromium globally.
    let mut cfg = RuntimeConfig::new(dir.path().join("default"));
    cfg.clock = Arc::new(clock.clone());
    let default_rt = NativeRuntime::open(cfg, memory_sink().0).unwrap();
    assert!(
        !default_rt
            .browser
            .backend_capabilities(BackendKind::HeadlessChromium)
            .available,
        "HeadlessChromium must not be registered globally on platform_default()"
    );

    // 2. Even when attached, unattested agent RPC calls cannot open headless Chromium directly.
    let headless = FakeBrowserBackend::new(BackendKind::HeadlessChromium);
    let rt = runtime(&dir.path().join("with-headless"), &clock, &[headless]);
    let err = rt
        .dispatch(
            "browser.session.open",
            &json!({"thread_id": "t-agent", "backend": "headless_chromium", "url": "http://127.0.0.1:8080/"}),
            &CallContext::agent("agent-1"),
        )
        .unwrap_err();
    assert_eq!(err.code, codes::CONSENT_REQUIRED);
}

#[test]
fn only_backends_given_to_the_runtime_count_as_present() {
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(0);
    let headless = FakeBrowserBackend::new(BackendKind::HeadlessChromium);
    let rt = runtime(dir.path(), &clock, std::slice::from_ref(&headless));
    assert!(rt.browser.has_backend(BackendKind::HeadlessChromium));
    assert!(!rt.browser.has_backend(BackendKind::WryChild));

    let bare = runtime(&dir.path().join("bare"), &clock, &[]);
    for kind in BackendKind::ALL {
        assert!(!bare.browser.has_backend(kind), "{kind:?}");
        assert!(
            !bare.browser.backend_capabilities(kind).available,
            "{kind:?}"
        );
    }
}

#[path = "browser/session_artifacts.rs"]
mod session_artifacts;

/// The screen check's preview secret: the headless tab takes it before it opens the page, a tab
/// that can't take it is closed with its profile, and an agent's request can never set it.
#[test]
fn a_headless_session_takes_its_origin_secret_before_the_page_opens() {
    use tamma_computer_use::browser::BrowserBackend as _;
    use tamma_computer_use::browser::{OpenSession, OriginSecret, UnattachedBackend};
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(0);
    let headless = FakeBrowserBackend::new(BackendKind::HeadlessChromium);
    let rt = runtime(dir.path(), &clock, std::slice::from_ref(&headless));
    let secret = OriginSecret {
        origin: "http://127.0.0.1:4000".into(),
        header: "X-Tamma-Preview".into(),
        value: "SECRETVALUE".into(),
    };
    let url = "http://127.0.0.1:4000/";
    rt.browser
        .open_headless_session_with_secret("t", Some(url.into()), Some(secret.clone()))
        .unwrap();
    assert_eq!(headless.origin_secrets(), vec![(secret.clone(), 0)]);
    assert_eq!(headless.navigated_urls(), [url]);
    assert!(!format!("{secret:?}").contains("SECRETVALUE"));

    headless.set_fail_origin_header(Some(tamma_computer_use::CuError::unavailable("no Fetch")));
    let err = rt
        .browser
        .open_headless_session_with_secret("t2", Some(url.into()), Some(secret.clone()))
        .unwrap_err();
    assert!(err.message.contains("no Fetch"), "{err}");
    let counts = rt.browser.counts();
    assert_eq!((counts.sessions, counts.open_profiles), (1, 1));
    assert_eq!(headless.navigated_urls(), [url]);

    let from_agent: OpenSession = serde_json::from_value(json!({
        "url": url,
        "origin_secret": {"origin": "http://127.0.0.1:4000", "header": "h", "value": "v"},
    }))
    .unwrap();
    assert!(from_agent.origin_secret.is_none());
    // Only the headless browser can add one.
    let err = UnattachedBackend::new(BackendKind::WryChild)
        .add_origin_header("tab", &secret)
        .unwrap_err();
    assert!(err.message.contains("can't add a header"), "{err}");
}

#[test]
fn filters_and_invalid_references_have_observable_broker_results() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeBrowserBackend::new(BackendKind::WryChild);
    let rt = runtime(
        dir.path(),
        &ManualClock::new(0),
        std::slice::from_ref(&fake),
    );
    let sid = call(
        &rt,
        "browser.session.open",
        json!({"thread_id":"t","profile":"default","url":"https://fixture.test"}),
    )
    .unwrap()["session_id"]
        .clone();
    let invoke = |method: &str, mut args: serde_json::Value| {
        args["thread_id"] = json!("t");
        args["session_id"] = sid.clone();
        call(&rt, method, args)
    };
    let all = invoke("browser.network", json!({})).unwrap();
    let entries = all["entries"].as_array().unwrap();
    let kind = entries[0]["resource_type"].as_str().unwrap();
    let status = entries[0]["status"].as_u64().unwrap();
    let expected: Vec<_> = entries
        .iter()
        .filter(|e| e["resource_type"] == kind && e["status"].as_u64().unwrap() >= status)
        .collect();
    assert_eq!(
        invoke(
            "browser.network",
            json!({"resource_type":kind.to_uppercase(),"min_status":status})
        )
        .unwrap()["entries"],
        json!(expected)
    );
    let console = invoke("browser.console", json!({"contains":"missing-string-42"})).unwrap();
    assert_eq!(console["entries"], json!([]));
    for reference in ["wrong", "aria-ref=gxex"] {
        assert!(invoke("browser.click", json!({"ref":reference})).is_err());
    }
    assert!(invoke("browser.viewport", json!({"preset":"no-such-preset"})).is_err());
    assert!(rt
        .dispatch(
            "browser.session.open",
            &json!({"thread_id":2}),
            &CallContext::human("fixture")
        )
        .unwrap_err()
        .message
        .contains("thread_id"));
}

#[test]
fn unknown_sessions_grants_and_reader_ids_are_reported_by_their_owners() {
    let dir = tempfile::tempdir().unwrap();
    let rt = runtime(dir.path(), &ManualClock::new(0), &[]);
    for err in [
        rt.browser.snapshot("t", "absent").unwrap_err(),
        rt.browser.session("t", "absent").unwrap_err(),
        rt.browser.close_session("t", "absent").unwrap_err(),
        rt.browser.revoke_grant("absent", "fixture").unwrap_err(),
        rt.browser.reader_attempt("absent", "copy").unwrap_err(),
        rt.devices.report("t", "absent").unwrap_err(),
        rt.devices.close("t", "absent").unwrap_err(),
        rt.computer.lease("absent").unwrap_err(),
        rt.computer.resume("t", "absent", true).unwrap_err(),
        rt.computer.release("t", "absent").unwrap_err(),
    ] {
        assert_eq!(err.kind, tamma_computer_use::ErrorKind::NotFound, "{err}");
    }
}
