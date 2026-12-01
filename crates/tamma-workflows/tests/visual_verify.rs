//! Visual UI testing workflow verify stage integration tests.
//!
//! Covers:
//! - headless browser execution against a local fixture HTTP server (no external network);
//! - broken-layout detection (overflow, overlap, off-screen, zero-size/invisible interactive);
//! - console-error detection (console.error + uncaught exceptions);
//! - broken links, broken images, WCAG AA contrast, and click/type/navigate interactions;
//! - result feeding `diff_review` and blocking completion ("done") when visual checks fail;
//! - screenshot artifacts written strictly outside the project repo and worktree;
//! - no visible window (`--headless=new`, `BackendKind::HeadlessChromium`, ephemeral profile);
//! - provisional governance action IDs and per-project UI auto-detection / plan-triggered runs.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::{git, pending_task, respond, status, Harness};
use serde_json::json;
use tamma_computer_use::browser::{
    find_chromium_binary, headless_launch_args, BackendKind, Viewport,
};
use tamma_workflows::governance::{
    resolve_threshold, shipped_catalog, AutonomyPolicy, Decision,
    PROVISIONAL_BROWSER_AUTOMATION_LEVEL,
};
use tamma_workflows::ports::ImplementPhase;
use tamma_workflows::visual_verify::{
    ACTION_BROWSER_CLICK, ACTION_BROWSER_OPEN, ACTION_BROWSER_SCREENSHOT, ACTION_BROWSER_TYPE,
    ACTION_VISUAL_VERIFY, EVENT_VISUAL_VERIFY_COMPLETED, VISUAL_VERIFY_ROLE,
};

/// Minimal 1x1 PNG (valid image for the clean fixture page).
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

const CLEAN_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>Clean Fixture</title>
  <style>
    body { margin: 0; padding: 24px; font-family: sans-serif; background: #ffffff; color: #111111; }
    main { max-width: 720px; display: flex; flex-direction: column; gap: 16px; }
    .row { display: flex; gap: 16px; align-items: center; }
    input { padding: 8px 12px; border: 1px solid #333333; color: #111111; background: #ffffff; }
    button { padding: 10px 18px; background: #0f4c81; color: #ffffff; border: 0; border-radius: 4px; cursor: pointer; }
    a { color: #0f4c81; }
  </style>
</head>
<body>
  <main>
    <h1 id="top">Fixture App</h1>
    <p>High-contrast accessible copy.</p>
    <img src="/pixel.png" width="32" height="32" alt="Badge" />
    <div class="row">
      <label for="name-input">Name</label>
      <input id="name-input" name="name" type="text" placeholder="Enter name" />
      <button id="save-btn" type="button" onclick="document.getElementById('status').textContent = 'Saved ' + document.getElementById('name-input').value">Save</button>
    </div>
    <p id="status">Ready</p>
    <nav class="row">
      <a href="/next">Next Page</a>
      <a href="#top">Back to top</a>
    </nav>
  </main>
</body>
</html>"##;

const NEXT_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>Next Fixture</title>
  <style>
    body { margin: 0; padding: 24px; font-family: sans-serif; background: #ffffff; color: #111111; }
    a { color: #0f4c81; }
  </style>
</head>
<body>
  <h1>Next Page Loaded</h1>
  <p>Navigation succeeded cleanly.</p>
  <a href="/clean">Return home</a>
</body>
</html>"##;

const BROKEN_LAYOUT_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>Broken Layout Fixture</title>
  <style>
    body { margin: 0; padding: 16px; background: #ffffff; color: #111111; font-family: sans-serif; }
    .overflow-box { width: 2400px; height: 40px; background: #eeeeee; }
    .overlap-a { position: absolute; top: 80px; left: 40px; width: 140px; height: 44px; background: #111111; color: #ffffff; }
    .overlap-b { position: absolute; top: 86px; left: 50px; width: 140px; height: 44px; background: #0f4c81; color: #ffffff; }
    .zero-btn { width: 0; height: 0; padding: 0; border: 0; overflow: hidden; display: inline-block; }
    .invis-btn { opacity: 0; width: 100px; height: 32px; }
    .low-contrast { color: #cccccc; background: #ffffff; font-size: 14px; }
  </style>
</head>
<body>
  <h1>Broken Page</h1>
  <div class="overflow-box">Too wide for viewport</div>
  <button class="overlap-a" type="button">Primary</button>
  <button class="overlap-b" type="button">Secondary</button>
  <button class="zero-btn" type="button">Zero</button>
  <button class="invis-btn" type="button">Ghost</button>
  <p class="low-contrast">Hard to read low contrast text</p>
  <img src="/missing.png" alt="Broken asset" />
  <a href="/does-not-exist">Dead link</a>
  <a href="#no-such-section">Dead anchor</a>
</body>
</html>"##;

const CONSOLE_ERROR_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>Console Error Fixture</title>
  <style>
    body { margin: 0; padding: 24px; background: #ffffff; color: #111111; font-family: sans-serif; }
  </style>
</head>
<body>
  <h1>Console Error Page</h1>
  <p>Clean layout, broken runtime script.</p>
  <script>
    console.error("Widget failed to initialize: missing state");
    setTimeout(() => { throw new Error("Unhandled dashboard crash"); }, 5);
  </script>
</body>
</html>"##;

struct FixtureServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl FixtureServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if stop_flag.load(Ordering::SeqCst) {
                    break;
                }
                serve_fixture(stream);
            }
        });
        FixtureServer {
            addr,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.addr.port())
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(100));
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn serve_fixture(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = [0u8; 4096];
    let Ok(n) = stream.read(&mut buf) else {
        return;
    };
    let req = String::from_utf8_lossy(&buf[..n]);
    let mut parts = req.lines().next().unwrap_or_default().split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let path = parts
        .next()
        .unwrap_or("/")
        .split(['?', '#'])
        .next()
        .unwrap_or("/");
    let (status, ct, body): (&str, &str, &[u8]) = match path {
        "/clean" | "/" => ("200 OK", "text/html; charset=utf-8", CLEAN_HTML.as_bytes()),
        "/next" => ("200 OK", "text/html; charset=utf-8", NEXT_HTML.as_bytes()),
        "/broken-layout" => (
            "200 OK",
            "text/html; charset=utf-8",
            BROKEN_LAYOUT_HTML.as_bytes(),
        ),
        "/console-error" => (
            "200 OK",
            "text/html; charset=utf-8",
            CONSOLE_ERROR_HTML.as_bytes(),
        ),
        "/pixel.png" => ("200 OK", "image/png", TINY_PNG),
        _ => ("404 Not Found", "text/plain; charset=utf-8", b"Not Found"),
    };
    let hdr = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(hdr.as_bytes());
    if method != "HEAD" {
        let _ = stream.write_all(body);
    }
}

#[test]
fn governance_registers_provisional_browser_actions_and_launch_is_strictly_headless() {
    let catalog = shipped_catalog();
    let default_policy = AutonomyPolicy::default();
    for key in [
        ACTION_VISUAL_VERIFY,
        ACTION_BROWSER_OPEN,
        ACTION_BROWSER_CLICK,
        ACTION_BROWSER_TYPE,
        ACTION_BROWSER_SCREENSHOT,
    ] {
        let desc = catalog.get(key).unwrap_or_else(|| panic!("missing {key}"));
        assert_eq!(
            desc.shipped_min_autonomy, PROVISIONAL_BROWSER_AUTOMATION_LEVEL,
            "{key} should carry provisional browser automation level"
        );
        assert!(
            desc.description
                .to_ascii_lowercase()
                .contains("provisional"),
            "{key} description must mark provisional status"
        );
        // Conservative default: at default dial (75), asks the user.
        let at_default =
            resolve_threshold(catalog, &default_policy, key, default_policy.global_dial);
        assert_eq!(
            at_default.decision,
            Decision::Human,
            "{key} at default dial"
        );
        // At dial >= provisional level, automated.
        let at_auto = resolve_threshold(
            catalog,
            &default_policy,
            key,
            PROVISIONAL_BROWSER_AUTOMATION_LEVEL,
        );
        assert_eq!(at_auto.decision, Decision::Automated, "{key} at level");
    }

    // No visible window: launch args must carry --headless=new and loopback-only CDP.
    let tmp = tempfile::tempdir().unwrap();
    let args = headless_launch_args(
        tmp.path(),
        Viewport {
            width: 1280,
            height: 800,
            scale_factor: 1,
            mobile: false,
        },
    );
    assert!(args.iter().any(|a| a == "--headless=new"));
    assert!(args
        .iter()
        .any(|a| a == "--remote-debugging-address=127.0.0.1"));
    assert!(BackendKind::HeadlessChromium.is_headless());
    assert!(!BackendKind::WryChild.is_headless());
}

#[test]
fn headless_clean_fixture_passes_saves_artifacts_outside_repo_and_feeds_review() {
    if find_chromium_binary().is_none() {
        eprintln!("skipping real-Chromium test: no Chromium binary found on host");
        return;
    }
    let server = FixtureServer::start();
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    // Dial 90 automates visual verify (85), push (80), PR (85); merge (95) still asks human.
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    h.implementer.on(
        ImplementPhase::Green,
        &[("src/ui.txt", "clean ui change\n")],
    );
    h.runner.outcomes(&[false, true]);

    let s = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "UI-1",
                "project_id": "web-app",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "preview_url": server.url("/clean"),
                "visual_verify": {
                    "enabled": true,
                    "interactions": [
                        { "kind": "type", "target": "Name", "value": "Ada", "label": "typed-name" },
                        { "kind": "click", "target": "Save", "expect_text": "Saved Ada", "label": "clicked-save" },
                        { "kind": "navigate", "target": "/next", "expect_text": "Next Page Loaded", "label": "nav-next" }
                    ]
                }
            }),
            "local:test",
        )
        .unwrap();
    assert_eq!(s["status"], "waiting", "{s}");
    let id = s["workflow_id"].as_str().unwrap().to_owned();

    // Accept the merge gate to finish the workflow.
    let task = pending_task(&wf, &id);
    assert_eq!(task["action_key"], "effect:forge.pr.merge");
    let finished = respond(&wf, &task, "accept", json!({}));
    assert_eq!(finished["workflow"]["status"], "completed", "{finished}");

    let st = status(&wf, &id);
    let vv = &st["outputs"]["visual_verify"];
    assert_eq!(vv["passed"], true, "{vv}");
    assert_eq!(vv["skipped"], false, "{vv}");
    assert_eq!(vv["blocks_completion"], false, "{vv}");
    assert_eq!(vv["role"], VISUAL_VERIFY_ROLE);
    assert_eq!(vv["headless"], true);
    assert_eq!(vv["backend"], "headless_chromium");
    assert_eq!(vv["checks"]["layout"]["passed"], true, "{vv}");
    assert_eq!(vv["checks"]["console_errors"]["passed"], true, "{vv}");
    assert_eq!(vv["checks"]["broken_links"]["passed"], true, "{vv}");
    assert_eq!(vv["checks"]["broken_images"]["passed"], true, "{vv}");
    assert_eq!(vv["checks"]["interactions"]["passed"], true, "{vv}");
    assert_eq!(vv["checks"]["interactions"]["executed_count"], 3, "{vv}");
    assert_eq!(vv["checks"]["contrast"]["passed"], true, "{vv}");
    assert!(
        vv["checks"]["contrast"]["measured_count"]
            .as_u64()
            .unwrap_or(0)
            > 0,
        "WCAG AA contrast must be measured on clean fixture"
    );
    assert_eq!(st["completion_blockers"].as_array().unwrap().len(), 0);

    // Screenshot artifacts saved strictly under the run's artifacts folder, outside repo & worktree.
    let shots = vv["screenshots"].as_array().unwrap();
    assert!(
        shots.len() >= 4,
        "expected initial + 3 interaction screenshots, got {}",
        shots.len()
    );
    let artifacts_dir = wf.visual_verify_artifacts_dir(&id);
    let canon_artifacts = std::fs::canonicalize(&artifacts_dir).unwrap();
    let canon_repo = std::fs::canonicalize(&repo).unwrap();
    assert!(
        !canon_artifacts.starts_with(&canon_repo),
        "artifacts must never live inside the project repo"
    );
    for shot in shots {
        let fname = shot["filename"].as_str().unwrap();
        let bytes = std::fs::read(artifacts_dir.join(fname)).unwrap();
        assert!(
            bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            "screenshot {fname} must be a real PNG"
        );
    }
    assert_eq!(
        git(&repo, &["status", "--porcelain"]),
        "",
        "project repo must remain completely clean"
    );

    // Review step received the structured visual verification result.
    let review_call = h
        .agent
        .calls()
        .into_iter()
        .find(|c| c.action == "review-diff")
        .expect("diff_review call");
    assert!(
        review_call
            .brief
            .contains("Visual UI verification (role: tester, headless headless_chromium): PASSED"),
        "diff_review must receive visual verification summary: {}",
        review_call.brief
    );

    // Clear event emitted for completion check & zero host path leakage.
    let events = h.events.lock().unwrap().clone();
    let base_str = h.base.to_string_lossy().to_string();
    let vv_event = events
        .iter()
        .find(|e| e.event_type == EVENT_VISUAL_VERIFY_COMPLETED)
        .expect("WORKFLOW.VISUAL_VERIFY.COMPLETED event");
    assert_eq!(vv_event.payload["passed"], true);
    assert_eq!(vv_event.payload["blocks_completion"], false);
    assert_eq!(vv_event.payload["role"], VISUAL_VERIFY_ROLE);
    assert_eq!(vv_event.payload["headless"], true);
    assert!(
        !serde_json::to_string(&vv_event.payload)
            .unwrap()
            .contains(&base_str),
        "visual verify event must not leak host absolute paths"
    );

    // Governance audit events recorded for each browser action used.
    let audited_actions: Vec<String> = events
        .iter()
        .filter(|e| e.event_type == "DECISION.AUDIT.MADE")
        .filter_map(|e| e.payload["actionId"].as_str().map(str::to_owned))
        .collect();
    for expected in [
        ACTION_BROWSER_OPEN,
        ACTION_BROWSER_SCREENSHOT,
        ACTION_BROWSER_TYPE,
        ACTION_BROWSER_CLICK,
    ] {
        assert!(
            audited_actions.iter().any(|a| a == expected),
            "expected DECISION.AUDIT.MADE for {expected}; got {audited_actions:?}"
        );
    }
}

#[test]
fn broken_layout_detected_feeds_review_and_blocks_completion() {
    if find_chromium_binary().is_none() {
        eprintln!("skipping real-Chromium test: no Chromium binary found on host");
        return;
    }
    let server = FixtureServer::start();
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/broken.txt", "broken\n")]);
    h.runner.outcomes(&[false, true]);

    let s = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "UI-2",
                "project_id": "web-app",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "preview_url": server.url("/broken-layout"),
                "visual_verify": "enabled",
            }),
            "local:test",
        )
        .unwrap();

    // Failing visual checks must block "done" even when scripted diff_review approves.
    assert_eq!(s["status"], "rejected", "{s}");
    assert!(
        h.forge.performed().is_empty(),
        "failing visual checks must block push/PR/merge"
    );

    let vv = &s["outputs"]["visual_verify"];
    assert_eq!(vv["passed"], false, "{vv}");
    assert_eq!(vv["blocks_completion"], true, "{vv}");
    assert_eq!(vv["role"], VISUAL_VERIFY_ROLE);
    assert_eq!(vv["headless"], true);
    assert_eq!(
        vv["checks"]["layout"]["passed"], false,
        "broken layout (overflow/overlap/zero-size/invisible) must fail: {vv}"
    );
    assert_eq!(
        vv["checks"]["broken_images"]["passed"], false,
        "broken image must fail: {vv}"
    );
    assert_eq!(
        vv["checks"]["broken_links"]["passed"], false,
        "broken links must fail: {vv}"
    );
    assert_eq!(
        vv["checks"]["contrast"]["passed"], false,
        "WCAG AA contrast violation must fail: {vv}"
    );

    // Check specific layout defect kinds appear in findings.
    let layout_findings: String = vv["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["check"] == "layout")
        .filter_map(|f| f["message"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for expected_kind in [
        "overflow",
        "overlap",
        "zero_size_interactive",
        "invisible_interactive",
    ] {
        assert!(
            layout_findings.contains(expected_kind),
            "expected `{expected_kind}` in layout findings:\n{layout_findings}"
        );
    }

    // Completion blocker exposed clearly for the completion-check consumer.
    let blockers = s["completion_blockers"].as_array().unwrap();
    assert_eq!(blockers.len(), 1);
    assert_eq!(blockers[0]["kind"], "visual_verify");
    assert_eq!(blockers[0]["blocks_completion"], true);

    // Review step still received the failing visual report.
    let review_call = h
        .agent
        .calls()
        .into_iter()
        .find(|c| c.action == "review-diff")
        .expect("diff_review call");
    assert!(
        review_call.brief.contains("FAILED (blocks completion)"),
        "diff_review must see visual failure findings: {}",
        review_call.brief
    );

    // Event emitted with blocks_completion = true.
    let events = h.events.lock().unwrap().clone();
    let vv_event = events
        .iter()
        .find(|e| e.event_type == EVENT_VISUAL_VERIFY_COMPLETED)
        .expect("visual verify event");
    assert_eq!(vv_event.payload["status"], "failed");
    assert_eq!(vv_event.payload["passed"], false);
    assert_eq!(vv_event.payload["blocks_completion"], true);
}

#[test]
fn console_error_detected_and_blocks_completion() {
    if find_chromium_binary().is_none() {
        eprintln!("skipping real-Chromium test: no Chromium binary found on host");
        return;
    }
    let server = FixtureServer::start();
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/console.txt", "console\n")]);
    h.runner.outcomes(&[false, true]);

    let s = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "UI-3",
                "project_id": "web-app",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "preview_url": server.url("/console-error"),
                "visual_verify": "enabled",
            }),
            "local:test",
        )
        .unwrap();

    assert_eq!(s["status"], "rejected", "{s}");
    assert!(h.forge.performed().is_empty());

    let vv = &s["outputs"]["visual_verify"];
    assert_eq!(vv["passed"], false, "{vv}");
    assert_eq!(vv["blocks_completion"], true, "{vv}");
    assert_eq!(vv["checks"]["console_errors"]["passed"], false, "{vv}");
    assert!(
        vv["checks"]["console_errors"]["issue_count"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "must record console errors: {vv}"
    );
    let console_findings: String = vv["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["check"] == "console_errors")
        .filter_map(|f| f["message"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        console_findings.contains("Widget failed to initialize"),
        "console error text must be captured in findings: {console_findings}"
    );
}

#[test]
fn auto_detects_ui_asks_at_default_dial_and_respects_disabled_config() {
    if find_chromium_binary().is_none() {
        eprintln!("skipping real-Chromium test: no Chromium binary found on host");
        return;
    }
    // 1. Project with static index.html auto-enables visual verify and asks for approval at default dial (75).
    let (h, repo) = Harness::new().with_git();
    std::fs::write(
        repo.join("index.html"),
        CLEAN_HTML.replace("/pixel.png", ""),
    )
    .unwrap();
    // Simplify index.html so there's no missing /pixel.png when served statically.
    std::fs::write(
        repo.join("index.html"),
        r##"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Auto UI</title>
        <style>body{background:#fff;color:#111;font-family:sans-serif;padding:24px}</style></head>
        <body><h1>Auto Detected UI</h1><p>Clean static page.</p></body></html>"##,
    )
    .unwrap();
    git(&repo, &["add", "index.html"]);
    git(
        &repo,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "add ui"],
    );

    let wf = h.open();
    // Dial 80: plan/test_spec/implement (75-80) are automated, but visual_verify (85 provisional) asks the user!
    wf.governance_dial_set(json!({"value": 80}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/a.txt", "ok\n")]);
    h.runner.outcomes(&[false, true]);

    let s = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "UI-4",
                "project_id": "auto-ui",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
            }),
            "local:test",
        )
        .unwrap();
    assert_eq!(s["status"], "waiting", "{s}");
    let id = s["workflow_id"].as_str().unwrap().to_owned();
    let task = pending_task(&wf, &id);
    assert_eq!(
        task["action_key"], ACTION_VISUAL_VERIFY,
        "at dial 80, provisional visual_verify (85) must ask the user"
    );

    // User approves -> runs headless against auto-served static index.html and passes!
    let _ = respond(&wf, &task, "accept", json!({}));
    let st = status(&wf, &id);
    let vv = &st["outputs"]["visual_verify"];
    assert_eq!(vv["passed"], true, "{vv}");
    assert_eq!(vv["skipped"], false, "{vv}");
    assert_eq!(vv["headless"], true);
    assert_eq!(vv["role"], VISUAL_VERIFY_ROLE);

    // 2. When explicitly disabled per project, visual_verify skips cleanly even with index.html present.
    let (h2, repo2) = Harness::new().with_git();
    std::fs::write(
        repo2.join("index.html"),
        "<!doctype html><html><body><h1>Disabled</h1></body></html>",
    )
    .unwrap();
    git(&repo2, &["add", "index.html"]);
    git(
        &repo2,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "add ui"],
    );
    let wf2 = h2.open();
    wf2.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h2.implementer
        .on(ImplementPhase::Green, &[("src/b.txt", "ok\n")]);
    h2.runner.outcomes(&[false, true]);
    let s2 = wf2
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "UI-5",
                "project_id": "disabled-ui",
                "repo_path": repo2.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "visual_verify": "disabled",
            }),
            "local:test",
        )
        .unwrap();
    assert_eq!(s2["status"], "completed", "{s2}");
    assert_eq!(s2["outputs"]["visual_verify"]["skipped"], true);
    assert_eq!(
        s2["outputs"]["visual_verify"]["skip_reason"],
        "disabled_by_project_config"
    );
}
