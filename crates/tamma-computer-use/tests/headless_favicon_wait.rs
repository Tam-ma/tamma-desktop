//! The headless backend's wait for Chrome's favicon request, against a real browser.
//!
//! After `load`, `navigate` and a click that loads a new document wait for Chrome's own favicon
//! request, so a broken icon's 404 is in the logs before anything reads them. Chrome sends no
//! such request again for an icon whose result it remembers from an earlier document of the tab,
//! so later documents of the same origin must not wait for one. A click whose navigation commits
//! after the first settle must still get the wait.
//!
//! Skips without a Chromium-based browser, unless `TAMMA_REQUIRE_HEADLESS_CHROME=1` (CI).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tamma_computer_use::browser::backend::TabTarget;
use tamma_computer_use::browser::{
    find_chromium_binary, BrowserBackend, HeadlessChromiumBackend, ProfileHandle, ProfileKind,
};

/// The backend's longest favicon wait is 5 s. A step that waited for an icon request that never
/// comes takes at least that long; one that did not wait takes a fraction of it.
const STEP_LIMIT: Duration = Duration::from_secs(2);

const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

struct Route {
    path: &'static str,
    status: &'static str,
    content_type: &'static str,
    body: Vec<u8>,
    delay: Duration,
}

fn page(path: &'static str, head: &str, body: &str) -> Route {
    Route {
        path,
        status: "200 OK",
        content_type: "text/html; charset=utf-8",
        body: format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>{path}</title>{head}</head><body>{body}</body></html>"
        )
        .into_bytes(),
        delay: Duration::ZERO,
    }
}

fn icon(path: &'static str) -> Route {
    Route {
        path,
        status: "200 OK",
        content_type: "image/png",
        body: PNG_1X1.to_vec(),
        delay: Duration::ZERO,
    }
}

/// A local HTTP server that answers `routes` (anything else is a 404) and logs every path it
/// answered.
struct Site {
    addr: SocketAddr,
    answered: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Site {
    fn start(routes: Vec<Route>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let routes = Arc::new(routes);
        let answered = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (answered_srv, stop_srv) = (answered.clone(), stop.clone());
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stop_srv.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { break };
                let (routes, answered) = (routes.clone(), answered_srv.clone());
                std::thread::spawn(move || serve(stream, &routes, &answered));
            }
        });
        Self {
            addr,
            answered,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn answered(&self, path: &str) -> usize {
        self.answered
            .lock()
            .unwrap()
            .iter()
            .filter(|p| *p == path)
            .count()
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve(mut stream: TcpStream, routes: &[Route], answered: &Mutex<Vec<String>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = [0u8; 4096];
    let n = stream.read(&mut buf).unwrap_or(0);
    if n == 0 {
        return;
    }
    let req = String::from_utf8_lossy(&buf[..n]);
    let path = req
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_owned();
    let (status, content_type, body, delay) = match routes.iter().find(|r| r.path == path) {
        Some(r) => (r.status, r.content_type, r.body.as_slice(), r.delay),
        None => (
            "404 Not Found",
            "text/plain",
            b"not found".as_slice(),
            Duration::ZERO,
        ),
    };
    std::thread::sleep(delay);
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
    answered.lock().unwrap().push(path);
}

/// A headless browser with one open tab, or `None` (skip) without a Chromium-based browser.
fn browser() -> Option<(HeadlessChromiumBackend, String, tempfile::TempDir)> {
    let Some(bin) = find_chromium_binary() else {
        assert!(
            std::env::var("TAMMA_REQUIRE_HEADLESS_CHROME").as_deref() != Ok("1"),
            "no Chromium-based browser on a machine that requires one"
        );
        eprintln!("skipped: no Chromium-based browser on this machine");
        return None;
    };
    let dir = tempfile::tempdir().unwrap();
    let profile = ProfileHandle {
        profile_id: "favicon-wait".into(),
        kind: ProfileKind::Ephemeral,
        dir: dir.path().join("profile"),
        open_id: "favicon-wait".into(),
    };
    std::fs::create_dir_all(&profile.dir).unwrap();
    let backend = HeadlessChromiumBackend::with_binary(Some(bin));
    let tab = backend.open_tab(TabTarget::Profile(&profile)).unwrap();
    Some((backend, tab, dir))
}

fn timed<T>(step: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let out = step();
    (out, start.elapsed())
}

fn click_link(backend: &HeadlessChromiumBackend, tab: &str, name: &str) -> Duration {
    let nodes = backend.snapshot(tab).unwrap();
    let node = nodes
        .iter()
        .find(|n| n.name.contains(name))
        .unwrap_or_else(|| panic!("no node named {name:?} in {nodes:?}"));
    let (res, elapsed) = timed(|| backend.click(tab, &node.node_id));
    res.unwrap();
    elapsed
}

fn pathname(backend: &HeadlessChromiumBackend, tab: &str) -> String {
    backend
        .evaluate_json(tab, "location.pathname")
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn later_documents_of_an_origin_do_not_wait_for_an_icon_chrome_remembers() {
    let Some((backend, tab, _dir)) = browser() else {
        return;
    };
    let site = Site::start(vec![
        page("/", "", "<h1>One</h1>"),
        page("/page2", "", "<h1>Two</h1><a href=\"/page3\">Go page 3</a>"),
        page("/page3", "", "<h1>Three</h1>"),
        page(
            "/icon-a",
            "<link rel=\"icon\" href=\"/ok.png\">",
            "<h1>Icon A</h1><a href=\"/icon-b\">Go icon B</a>",
        ),
        page(
            "/icon-b",
            "<link rel=\"icon\" href=\"/ok.png\">",
            "<h1>Icon B</h1>",
        ),
        icon("/ok.png"),
    ]);

    // The first document waits for Chrome's automatic `/favicon.ico` probe (a 404 here).
    backend.navigate(&tab, &site.url("/")).unwrap();
    assert_eq!(
        site.answered("/favicon.ico"),
        1,
        "the first document must wait for Chrome's /favicon.ico probe"
    );

    // Chrome remembers that result: later documents without an icon send no request, and
    // neither a navigation nor a click to one may wait for it.
    let (res, navigate_step) = timed(|| backend.navigate(&tab, &site.url("/page2")));
    res.unwrap();
    assert!(
        navigate_step < STEP_LIMIT,
        "navigating to a second document of the origin took {navigate_step:?}"
    );
    let click_step = click_link(&backend, &tab, "Go page 3");
    assert_eq!(pathname(&backend, &tab), "/page3");
    assert!(
        click_step < STEP_LIMIT,
        "clicking through to a third document of the origin took {click_step:?}"
    );

    // A newly declared icon is waited for once, then remembered like the probe.
    backend.navigate(&tab, &site.url("/icon-a")).unwrap();
    assert_eq!(
        site.answered("/ok.png"),
        1,
        "a newly declared icon must be waited for"
    );
    let click_step = click_link(&backend, &tab, "Go icon B");
    assert_eq!(pathname(&backend, &tab), "/icon-b");
    assert!(
        click_step < STEP_LIMIT,
        "clicking through to a document with an already fetched icon took {click_step:?}"
    );
    backend.close_tab(&tab);
}

#[test]
fn a_click_navigation_that_commits_after_the_settle_still_waits_for_its_icon() {
    let Some((backend, tab, _dir)) = browser() else {
        return;
    };
    let mut slow = page(
        "/slow",
        // The blocking script holds parsing, so for a while after the commit the icon is not
        // declared yet and the document has not loaded.
        "<script src=\"/slow.js\"></script><link rel=\"icon\" href=\"/slow-icon.png\">",
        "<h1>Slow</h1>",
    );
    // Longer than the 1.5 s settle that follows the click.
    slow.delay = Duration::from_millis(2500);
    // Slow enough that a click returning without waiting for it finds no 404 in the log.
    let slow_icon = Route {
        path: "/slow-icon.png",
        status: "404 Not Found",
        content_type: "text/plain",
        body: b"not found".to_vec(),
        delay: Duration::from_millis(1500),
    };
    let slow_script = Route {
        path: "/slow.js",
        status: "200 OK",
        content_type: "text/javascript",
        body: b"window.slowScriptRan = true;".to_vec(),
        delay: Duration::from_millis(1000),
    };
    let site = Site::start(vec![
        page("/", "", "<h1>Start</h1><a href=\"/slow\">Go slow</a>"),
        slow,
        slow_script,
        slow_icon,
    ]);
    backend.navigate(&tab, &site.url("/")).unwrap();

    click_link(&backend, &tab, "Go slow");
    assert_eq!(
        pathname(&backend, &tab),
        "/slow",
        "the click must wait for the navigation to commit"
    );
    let icon_logged = backend
        .network(&tab)
        .unwrap()
        .iter()
        .any(|n| n.url.ends_with("/slow-icon.png") && n.status == 404);
    assert!(
        icon_logged,
        "the click must wait for the new document's icon 404: {:?}",
        backend.network(&tab).unwrap()
    );
    backend.close_tab(&tab);
}
