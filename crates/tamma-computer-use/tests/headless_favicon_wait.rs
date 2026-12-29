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

mod chrome_test_group;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrome_test_group::assert_in_chrome_test_group;
use tamma_computer_use::browser::backend::{NetworkEntry, TabTarget};
use tamma_computer_use::browser::{
    find_chromium_binary, BrowserBackend, HeadlessChromiumBackend, ProfileHandle, ProfileKind,
};

/// The backend's longest favicon wait is 5 s. A step that waited for an icon request that never
/// comes takes at least that long. One that did not wait can still take two 1.5 s settles when a
/// click loads a new document, plus `load`.
const STEP_LIMIT: Duration = Duration::from_millis(4000);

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
    /// A `Location` header, for redirects.
    location: Option<&'static str>,
    /// Holds the answer until the server has received a request for this path.
    after: Option<&'static str>,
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
        location: None,
        after: None,
    }
}

fn icon(path: &'static str) -> Route {
    Route {
        path,
        status: "200 OK",
        content_type: "image/png",
        body: PNG_1X1.to_vec(),
        delay: Duration::ZERO,
        location: None,
        after: None,
    }
}

/// A local HTTP server that answers `routes` (anything else is a 404). It logs every path it
/// received, and every path it answered. A path goes in the answered log just before the
/// server writes the answer, so a step that returned only after Chrome had the answer always
/// finds it there, and one that returned before the server answered never does.
struct Site {
    addr: SocketAddr,
    received: Arc<Mutex<Vec<String>>>,
    answered: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Site {
    fn start(routes: Vec<Route>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let routes = Arc::new(routes);
        let received = Arc::new(Mutex::new(Vec::new()));
        let answered = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (received_srv, answered_srv, stop_srv) =
            (received.clone(), answered.clone(), stop.clone());
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stop_srv.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { break };
                let (routes, received, answered) =
                    (routes.clone(), received_srv.clone(), answered_srv.clone());
                std::thread::spawn(move || serve(stream, &routes, &received, &answered));
            }
        });
        Self {
            addr,
            received,
            answered,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn received(&self, path: &str) -> usize {
        count(&self.received, |p| p == path)
    }

    fn answered(&self, path: &str) -> usize {
        count(&self.answered, |p| p == path)
    }

    fn received_starting_with(&self, prefix: &str) -> usize {
        count(&self.received, |p| p.starts_with(prefix))
    }
}

fn count(log: &Mutex<Vec<String>>, matches: impl Fn(&str) -> bool) -> usize {
    log.lock().unwrap().iter().filter(|p| matches(p)).count()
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

/// The server closes the first connection that asks for this path, without an answer.
const DROPPED_ONCE: &str = "/dropped-once.ico";

fn serve(
    mut stream: TcpStream,
    routes: &[Route],
    received: &Mutex<Vec<String>>,
    answered: &Mutex<Vec<String>>,
) {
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
    received.lock().unwrap().push(path.clone());
    if path == DROPPED_ONCE && count(received, |p| p == DROPPED_ONCE) == 1 {
        return;
    }
    let route = routes.iter().find(|r| r.path == path);
    if let Some(first) = route.and_then(|r| r.after) {
        // The bound only ends a test whose page never asks for `first`.
        let deadline = Instant::now() + Duration::from_secs(20);
        while count(received, |p| p == first) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    let (status, content_type, body, delay, location) = match route {
        Some(r) => (
            r.status,
            r.content_type,
            r.body.as_slice(),
            r.delay,
            r.location,
        ),
        None => (
            "404 Not Found",
            "text/plain",
            b"not found".as_slice(),
            Duration::ZERO,
            None,
        ),
    };
    std::thread::sleep(delay);
    answered.lock().unwrap().push(path);
    let location = location
        .map(|to| format!("Location: {to}\r\n"))
        .unwrap_or_default();
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{location}Connection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

/// A headless browser with one open tab, or `None` (skip) without a Chromium-based browser.
fn browser() -> Option<(HeadlessChromiumBackend, String, tempfile::TempDir)> {
    browser_with(|backend| backend)
}

/// [`browser`], with `configure` applied to the backend before it opens the tab.
fn browser_with(
    configure: impl FnOnce(HeadlessChromiumBackend) -> HeadlessChromiumBackend,
) -> Option<(HeadlessChromiumBackend, String, tempfile::TempDir)> {
    assert_in_chrome_test_group();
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
    let backend = configure(HeadlessChromiumBackend::with_binary(Some(bin)));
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

/// Whether Windows refused Chrome a socket for the icon of the document at `doc_url`
/// (`WSAENOBUFS`), so the request never reached the server. That is the machine's state, not
/// the backend's wait. Any other failure, or no request at all, is not this.
fn icon_lost_to_no_buffer_space(network: &[NetworkEntry], doc_url: &str) -> bool {
    let Some(loader) = network
        .iter()
        .find(|n| n.url == doc_url)
        .and_then(|n| n.loader_id.as_deref())
    else {
        return false;
    };
    network.iter().any(|n| {
        n.url == "failed:net::ERR_NO_BUFFER_SPACE"
            && n.resource_type == "other"
            && n.initiator_type.as_deref() == Some("other")
            && n.loader_id.as_deref() == Some(loader)
    })
}

#[test]
fn only_an_icon_request_refused_for_buffer_space_repeats_the_visit() {
    let entry = |url: &str, resource_type: &str, initiator: &str, loader: &str| NetworkEntry {
        method: "GET".into(),
        url: url.into(),
        status: 0,
        status_text: None,
        resource_type: resource_type.into(),
        request_headers: Vec::new(),
        request_id: None,
        initiator_type: Some(initiator.into()),
        loader_id: Some(loader.into()),
    };
    let doc = "http://127.0.0.1:1/slow";
    let page = || entry(doc, "document", "script", "slow");
    let lost = |url, resource_type, initiator, loader| {
        let network = [page(), entry(url, resource_type, initiator, loader)];
        icon_lost_to_no_buffer_space(&network, doc)
    };
    const NO_BUFFER: &str = "failed:net::ERR_NO_BUFFER_SPACE";
    assert!(lost(NO_BUFFER, "other", "other", "slow"));
    for other_error in [
        "failed:net::ERR_FAILED",
        "failed:net::ERR_CONNECTION_REFUSED",
    ] {
        assert!(!lost(other_error, "other", "other", "slow"));
    }
    assert!(!lost(NO_BUFFER, "script", "other", "slow"), "not an icon");
    assert!(
        !lost(NO_BUFFER, "other", "script", "slow"),
        "a request the page's script made"
    );
    assert!(
        !lost(NO_BUFFER, "other", "other", "start"),
        "another document's"
    );
    assert!(!icon_lost_to_no_buffer_space(&[page()], doc));
}

/// Visits to the slow page before the test gives up on a machine without socket buffers.
const MAX_VISITS: usize = 3;

#[test]
fn a_click_navigation_that_commits_after_the_settle_still_waits_for_its_icon() {
    let Some((backend, tab, _dir)) = browser() else {
        return;
    };
    // Kept until the test ends. Dropping a site connects to it to end its thread, which can hang
    // without socket buffers, and a site still listening keeps its port from being used again.
    let mut sites = Vec::new();
    for visit in 1..=MAX_VISITS {
        // A new origin each time, so Chrome remembers nothing of an earlier visit's icon.
        sites.push(slow_site());
        let site = &sites[visit - 1];
        backend.navigate(&tab, &site.url("/")).unwrap();

        click_link(&backend, &tab, "Go slow");
        assert_eq!(
            pathname(&backend, &tab),
            "/slow",
            "the click must wait for the navigation to commit"
        );
        let network = backend.network(&tab).unwrap();
        let icon_url = site.url("/slow-icon.png");
        if network.iter().any(|n| n.url == icon_url && n.status == 404) {
            break;
        }
        assert!(
            visit < MAX_VISITS && icon_lost_to_no_buffer_space(&network, &site.url("/slow")),
            "the click must wait for the new document's icon 404 (visit {visit}): {network:?}"
        );
        eprintln!("visit {visit}: no socket buffers for the icon request; visiting again");
    }
    backend.close_tab(&tab);
}

fn slow_site() -> Site {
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
        location: None,
        after: None,
    };
    let slow_script = Route {
        path: "/slow.js",
        status: "200 OK",
        content_type: "text/javascript",
        body: b"window.slowScriptRan = true;".to_vec(),
        delay: Duration::from_millis(1000),
        location: None,
        after: None,
    };
    Site::start(vec![
        page("/", "", "<h1>Start</h1><a href=\"/slow\">Go slow</a>"),
        slow,
        slow_script,
        slow_icon,
    ])
}

/// Longer than the 1.5 s settle cap, so only the favicon wait can see these icons' 404s.
const LATE_ICON_DELAY: Duration = Duration::from_millis(2500);

fn not_found_after(path: &'static str, delay: Duration) -> Route {
    Route {
        path,
        status: "404 Not Found",
        content_type: "text/plain",
        body: b"not found".to_vec(),
        delay,
        location: None,
        after: None,
    }
}

fn icon_404_logged(backend: &HeadlessChromiumBackend, tab: &str, path: &str) -> bool {
    backend
        .network(tab)
        .unwrap()
        .iter()
        .any(|n| n.url.ends_with(path) && n.status == 404)
}

#[test]
fn documents_whose_only_icon_is_a_data_url_do_not_wait_for_an_icon_request() {
    let Some((backend, tab, _dir)) = browser() else {
        return;
    };
    // Chrome reads a `data:` icon without a network request, and does not probe
    // `/favicon.ico` while an icon is declared.
    let data_icon = "<link rel=\"icon\" href=\"data:image/svg+xml,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%2F%3E\">";
    let site = Site::start(vec![
        page("/one", data_icon, "<h1>One</h1>"),
        page("/two", data_icon, "<h1>Two</h1>"),
    ]);
    for path in ["/one", "/two"] {
        let (res, step) = timed(|| backend.navigate(&tab, &site.url(path)));
        res.unwrap();
        assert!(
            step < STEP_LIMIT,
            "navigating to {path}, whose only icon is a data: URL, took {step:?}"
        );
    }
    assert_eq!(site.answered("/favicon.ico"), 0);
    backend.close_tab(&tab);
}

#[test]
fn a_redirected_favicon_is_remembered_under_the_url_chrome_requested() {
    let Some((backend, tab, _dir)) = browser() else {
        return;
    };
    let site = Site::start(vec![
        page("/", "", "<h1>One</h1>"),
        page("/page2", "", "<h1>Two</h1>"),
        Route {
            path: "/favicon.ico",
            status: "301 Moved Permanently",
            content_type: "text/plain",
            body: Vec::new(),
            delay: Duration::ZERO,
            location: Some("/real.png"),
            after: None,
        },
        icon("/real.png"),
    ]);
    backend.navigate(&tab, &site.url("/")).unwrap();
    assert_eq!(
        site.answered("/real.png"),
        1,
        "the probe must follow the redirect"
    );
    let (res, step) = timed(|| backend.navigate(&tab, &site.url("/page2")));
    res.unwrap();
    assert!(
        step < STEP_LIMIT,
        "a second document after a redirected /favicon.ico probe took {step:?}"
    );
    backend.close_tab(&tab);
}

#[test]
fn an_icon_a_later_document_adds_in_its_load_handler_is_waited_for() {
    let Some((backend, tab, _dir)) = browser() else {
        return;
    };
    let site = Site::start(vec![
        page("/", "", "<h1>One</h1>"),
        page(
            "/late",
            "<script>addEventListener('load', () => { const l = document.createElement('link'); l.rel = 'icon'; l.href = '/late-icon.png'; document.head.append(l); });</script>",
            "<h1>Late icon</h1>",
        ),
        not_found_after("/late-icon.png", LATE_ICON_DELAY),
        page(
            "/late-task",
            "<script>addEventListener('load', () => setTimeout(() => { const l = document.createElement('link'); l.rel = 'icon'; l.href = '/late-task-icon.png'; document.head.append(l); }, 0));</script>",
            "<h1>Late icon from a task</h1>",
        ),
        not_found_after("/late-task-icon.png", LATE_ICON_DELAY),
    ]);
    // The first document's probe is fetched, so the origin's /favicon.ico is remembered.
    backend.navigate(&tab, &site.url("/")).unwrap();
    backend.navigate(&tab, &site.url("/late")).unwrap();
    assert!(
        icon_404_logged(&backend, &tab, "/late-icon.png"),
        "navigate must wait for the icon the load handler declared: {:?}",
        backend.network(&tab).unwrap()
    );
    // The same, when the load handler declares the icon from a task it queues.
    backend.navigate(&tab, &site.url("/late-task")).unwrap();
    assert!(
        icon_404_logged(&backend, &tab, "/late-task-icon.png"),
        "navigate must wait for the icon the load handler's task declared: {:?}",
        backend.network(&tab).unwrap()
    );
    backend.close_tab(&tab);
}

#[test]
fn a_page_that_never_finishes_loading_does_not_stall_later_clicks() {
    let Some((backend, tab, _dir)) = browser() else {
        return;
    };
    let site = Site::start(vec![
        page("/", "", "<h1>Start</h1><a href=\"/hung\">Go hung</a>"),
        // The image never arrives, so the document never stops loading.
        page(
            "/hung",
            "",
            "<h1>Hung</h1><img src=\"/hang.png\" alt=\"\"><button onclick=\"void 0\">Do nothing</button>",
        ),
        not_found_after("/hang.png", Duration::from_secs(120)),
    ]);
    backend.navigate(&tab, &site.url("/")).unwrap();
    click_link(&backend, &tab, "Go hung");
    assert_eq!(pathname(&backend, &tab), "/hung");
    // A click that navigates nowhere: the settle runs into its 1.5 s cap (the image is still in
    // flight), but nothing may wait for a commit that is not coming. Prove by order rather than
    // wall clock so coverage-instrumented runners cannot flake: `/hang.png` is held for 120 s,
    // so returning while it is still unanswered proves the click did not wait for the page load.
    let step = click_link(&backend, &tab, "Do nothing");
    assert!(
        site.received("/hang.png") >= 1,
        "Chrome must have requested the hung image while on /hung"
    );
    assert_eq!(
        site.answered("/hang.png"),
        0,
        "click waited for the hung image to finish loading ({step:?})"
    );
    backend.close_tab(&tab);
}

/// How long the two tests below hold an icon's answer. Each shrinks one of the backend's favicon
/// waits and stretches the other far past this, so a step that is bounded only by the stretched
/// wait returns after the server answers, and a correct step returns long before.
const ICON_HOLD: Duration = Duration::from_secs(30);

#[test]
fn an_icon_request_that_never_finishes_is_waited_for_only_once() {
    // One request is waited for at most 2 s; a settle may wait 60 s past its cap in all. A
    // navigate therefore waits for the hung icon 2 s after `load` and then settles for 1.5 s.
    // A settle that waited for the same request again would wait until the server answers.
    let Some((backend, tab, _dir)) = browser_with(|backend| {
        backend.with_favicon_wait_limits(Duration::from_secs(2), Duration::from_secs(60))
    }) else {
        return;
    };
    let site = Site::start(vec![
        page(
            "/",
            "<link rel=\"icon\" href=\"/hung-icon.png\">",
            "<h1>Hung icon</h1>",
        ),
        not_found_after("/hung-icon.png", ICON_HOLD),
    ]);
    backend.navigate(&tab, &site.url("/")).unwrap();
    assert_eq!(
        site.received("/hung-icon.png"),
        1,
        "Chrome must have requested the icon once while navigate waited for it"
    );
    assert_eq!(
        site.answered("/hung-icon.png"),
        0,
        "navigate waited for the icon request again after its 2 s and returned only once the \
         server answered it, {ICON_HOLD:?} after the request"
    );
    backend.close_tab(&tab);
}

/// Longer than the 1.5 s settle that follows a click, and well inside the 5 s that the settle
/// then waits for one of Chrome's favicon requests.
const CLICK_ICON_DELAY: Duration = Duration::from_millis(3000);

#[test]
fn a_click_that_points_the_icon_at_a_slow_url_returns_only_after_the_server_answered_it() {
    let Some((backend, tab, _dir)) = browser() else {
        return;
    };
    let site = Site::start(vec![
        icon("/ok.ico"),
        page(
            "/",
            "<link id=\"ic\" rel=\"icon\" href=\"/ok.ico\">",
            "<h1>Slow icon</h1><button onclick=\"document.getElementById('ic').href = '/slow-click-icon.png'\">Swap icon</button>",
        ),
        not_found_after("/slow-click-icon.png", CLICK_ICON_DELAY),
    ]);
    backend.navigate(&tab, &site.url("/")).unwrap();
    assert_eq!(
        site.answered("/ok.ico"),
        1,
        "navigate must wait for the first icon"
    );
    click_link(&backend, &tab, "Swap icon");
    // Chrome sends the request during the click's 1.5 s settle. Only one that it has sent by
    // then is waited for, so without it this test checks nothing.
    assert_eq!(
        site.received("/slow-click-icon.png"),
        1,
        "Chrome did not request the new icon before the click returned"
    );
    assert_eq!(
        site.answered("/slow-click-icon.png"),
        1,
        "the click returned before the server answered the icon it pointed the page at, so its \
         404 was not in the log yet: {:?}",
        backend.network(&tab).unwrap()
    );
    assert!(icon_404_logged(&backend, &tab, "/slow-click-icon.png"));
    backend.close_tab(&tab);
}

/// How often, and how many times, the page below points its icon at a new URL that never
/// answers, starting at the click. The swaps go on for about 13 s.
const ICON_SWAP_EVERY_MS: u32 = 700;
const ICON_SWAPS: u32 = 20;

#[test]
fn a_page_that_keeps_swapping_to_hung_icons_does_not_hold_a_click_past_the_bound() {
    // Each request is waited for up to 60 s, but a settle waits at most 2 s past its cap in
    // all, so the click returns after about 3.5 s, while the page is still swapping. Without
    // the total bound the click would wait for every swap, and then 60 s for the last one.
    let Some((backend, tab, _dir)) = browser_with(|backend| {
        backend.with_favicon_wait_limits(Duration::from_secs(60), Duration::from_secs(2))
    }) else {
        return;
    };
    let mut routes = vec![
        icon("/ok.ico"),
        page(
            "/",
            "<link id=\"ic\" rel=\"icon\" href=\"/ok.ico\">",
            &format!(
                "<h1>Swapping icons</h1><button onclick=\"window.swaps = 0; const swap = () => {{ document.getElementById('ic').href = '/hung-' + swaps + '.png'; swaps += 1; }}; swap(); const t = setInterval(() => {{ swap(); if (swaps === {ICON_SWAPS}) clearInterval(t); }}, {ICON_SWAP_EVERY_MS});\">Swap icons</button>"
            ),
        ),
    ];
    for n in 0..ICON_SWAPS {
        let path: &'static str = Box::leak(format!("/hung-{n}.png").into_boxed_str());
        routes.push(not_found_after(path, ICON_HOLD));
    }
    let site = Site::start(routes);
    backend.navigate(&tab, &site.url("/")).unwrap();
    click_link(&backend, &tab, "Swap icons");
    // The page's own count, not the server's: Chrome opens at most 6 connections to a host, so
    // the hung icons hold back its later icon requests.
    let swaps = backend.evaluate_json(&tab, "window.swaps").unwrap();
    assert!(
        site.received_starting_with("/hung-") >= 1,
        "Chrome never requested a swapped icon during the click"
    );
    assert!(
        swaps.as_u64().unwrap() < u64::from(ICON_SWAPS),
        "the click returned only after the page had made all {ICON_SWAPS} swaps ({swaps}), so \
         the settle kept waiting for new icon requests past its total bound"
    );
    backend.close_tab(&tab);
}

/// Missing icons the page below declares in one turn, each replacing the one before.
const REPLACED_ICONS: usize = 12;

#[test]
fn missing_icons_replaced_in_the_turn_that_declared_them_are_all_logged() {
    let Some((backend, tab, _dir)) = browser() else {
        return;
    };
    // Chrome asks for the icon it finds declared when it gets round to it, so of icons declared
    // and replaced in one turn it requests one or two and never the rest. What the log shows must
    // not depend on which.
    let site = Site::start(vec![
        icon("/ok.ico"),
        icon("/app/favicon.ico"),
        page(
            "/",
            "<link rel=\"icon\" href=\"/ok.ico\">",
            &format!(
                "<h1>Replaced icons</h1><button onclick=\"const l = document.createElement('link'); l.rel = 'icon'; document.head.append(l); for (let i = 0; i < {REPLACED_ICONS}; i++) l.href = '/missing-' + i + '.ico'; l.href = 'favicon.ico'; history.replaceState(null, '', '/app/');\">Replace icons</button>"
            ),
        ),
    ]);
    backend.navigate(&tab, &site.url("/")).unwrap();
    assert!(backend.console(&tab).unwrap().is_empty());
    click_link(&backend, &tab, "Replace icons");
    let console = backend.console(&tab).unwrap();
    let mut expected = (0..REPLACED_ICONS)
        .map(|i| format!("/missing-{i}.ico"))
        .collect::<Vec<_>>();
    // Declared at `/`, before the page changed its URL to `/app/`.
    expected.push("/favicon.ico".to_owned());
    for path in expected {
        let url = site.url(&path);
        let logged = console
            .iter()
            .filter(|e| e.level == "error" && e.url.as_deref() == Some(url.as_str()))
            .count();
        // Chrome may still ask for one after the backend did, and log it again.
        assert!(
            logged >= 1,
            "{path} is not logged: {console:?}; the server received {:?}; network: {:?}",
            site.received.lock().unwrap(),
            backend.network(&tab)
        );
    }
    let found = site.url("/app/favicon.ico");
    assert!(console.iter().all(|e| e.url.as_deref() != Some(&found)));
    backend.close_tab(&tab);
}

#[test]
fn a_replaced_icon_whose_connection_drops_once_is_still_logged() {
    let Some((backend, tab, _dir)) = browser() else {
        return;
    };
    let site = Site::start(vec![
        icon("/ok.ico"),
        page(
            "/",
            "<link rel=\"icon\" href=\"/ok.ico\">",
            &format!("<button onclick=\"const l = document.querySelector('link'); l.href = '{DROPPED_ONCE}'; l.href = '/ok.ico';\">Replace icon</button>"),
        ),
    ]);
    backend.navigate(&tab, &site.url("/")).unwrap();
    click_link(&backend, &tab, "Replace icon");
    let console = backend.console(&tab).unwrap();
    assert_eq!(site.received(DROPPED_ONCE), 2, "{console:?}");
    let logged = console.iter().map(|e| e.url.clone()).collect::<Vec<_>>();
    assert_eq!(logged, [Some(site.url(DROPPED_ONCE))], "{console:?}");
    backend.close_tab(&tab);
}

/// A page that moves to `/clean` once Chrome has asked for its `icon`, which is missing. The icon
/// is answered only once `/clean` runs, so its result always comes too late for the page that
/// asked.
fn site_that_moves_on_before_its_icon_is_answered(head: &str, icon_path: &'static str) -> Site {
    let after = |mut route: Route, path: &'static str| {
        route.after = Some(path);
        route
    };
    Site::start(vec![
        page(
            "/",
            head,
            "<h1>One</h1><script>addEventListener('load', () => fetch('/icon-asked').then(() => location.replace('/clean')));</script>",
        ),
        after(icon("/icon-asked"), icon_path),
        after(not_found_after(icon_path, Duration::ZERO), "/clean-runs.js"),
        page("/clean", "", "<h1>Clean</h1><script src=\"/clean-runs.js\"></script>"),
    ])
}

/// The console errors about `icon_path` after a visit to that site: whether each belongs to the
/// page the tab ended on.
fn icon_errors_after_moving_on(head: &str, icon_path: &'static str) -> Option<Vec<bool>> {
    let (backend, tab, _dir) = browser()?;
    let site = site_that_moves_on_before_its_icon_is_answered(head, icon_path);
    let current = backend.navigate(&tab, &site.url("/")).unwrap().loader_id;
    assert_eq!(pathname(&backend, &tab), "/clean");
    let received = site.received.lock().unwrap().clone();
    let at = |path: &str| received.iter().position(|p| p == path);
    assert!(
        at(icon_path).unwrap() < at("/clean").unwrap(),
        "the first page's icon was asked for: {received:?}"
    );
    let console = backend.console(&tab).unwrap();
    let network = backend.network(&tab).unwrap();
    let errors = console
        .iter()
        .filter(|e| e.url.as_deref() == Some(site.url(icon_path).as_str()))
        .map(|e| {
            let request = network.iter().find(|n| n.request_id == e.request_id);
            request.unwrap().loader_id == current
        })
        .collect();
    backend.close_tab(&tab);
    Some(errors)
}

/// Not `/favicon.ico`: that one is checked only if the page was read before it moved on, which
/// nothing here makes certain. The scripted-browser tests cover it.
#[test]
fn a_missing_icon_is_logged_when_its_page_moves_on_before_the_answer() {
    let declared = "<link rel=\"icon\" href=\"/declared.ico\">";
    if let Some(errors) = icon_errors_after_moving_on(declared, "/declared.ico") {
        assert_eq!(errors, [false], "once, under the page that declared it");
    }
}

/// `/clean` makes the same request by itself, so only an error of the first page counts.
#[test]
fn chromes_own_favicon_request_is_not_logged_when_its_page_moves_on() {
    if let Some(errors) = icon_errors_after_moving_on("", "/favicon.ico") {
        assert!(errors.iter().all(|current| *current), "{errors:?}");
    }
}
