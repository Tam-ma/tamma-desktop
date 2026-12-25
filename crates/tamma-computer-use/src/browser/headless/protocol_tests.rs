#![allow(clippy::unwrap_used)]

use super::super::cdp::TestPeer;
use super::*;

// The peer only replies once it receives a command, so draining events cannot consume a future
// reply.
fn serve(mut peer: TestPeer, image: Value) -> Vec<Value> {
    let mut calls = Vec::new();
    let mut text = String::new();
    while let Some(request) = peer.command() {
        let method = request["method"].as_str().unwrap();
        let params = &request["params"];
        let result = match method {
            "Page.navigate" => {
                peer.send(&json!({"method":"Page.frameNavigated","sessionId":"session","params":{"frame":{"url":params["url"]}}}));
                peer.send(
                    &json!({"method":"Page.loadEventFired","sessionId":"session","params":{}}),
                );
                json!({"loaderId":"fixture"})
            }
            "Input.insertText" => {
                text = params["text"].as_str().unwrap().into();
                json!({})
            }
            "Input.dispatchKeyEvent" => {
                if params["type"] == "rawKeyDown" {
                    text.clear();
                }
                json!({})
            }
            "Runtime.evaluate" => {
                let expr = params["expression"].as_str().unwrap();
                let value = if expr == SNAPSHOT_JS {
                    json!([{"node_id":"field","role":"textbox","value":text}])
                } else if expr == "window.location.href" {
                    Value::Null
                } else if expr.contains("supports_insert_text") {
                    json!({"ok":true,"supports_insert_text":true,"had_value":!text.is_empty()})
                } else if expr == "throw" {
                    peer.send(&json!({"id":request["id"],"result":{"exceptionDetails":{"text":"evaluation failed"}}}));
                    calls.push(request);
                    continue;
                } else {
                    json!({"ok":true})
                };
                json!({"result":{"value":value}})
            }
            "Page.captureScreenshot" => image.clone(),
            _ => json!({}),
        };
        peer.send(&json!({"id":request["id"],"result":result}));
        let done = method == "Browser.close";
        calls.push(request);
        if done {
            break;
        }
    }
    calls
}

fn tab_fixture() -> (HeadlessChromiumBackend, std::thread::JoinHandle<Vec<Value>>) {
    fixture_with_image(json!({"data":"AQID"}))
}

fn fixture_with_image(
    image: Value,
) -> (HeadlessChromiumBackend, std::thread::JoinHandle<Vec<Value>>) {
    let (cdp, peer) = TestPeer::pair();
    let worker = std::thread::spawn(move || serve(peer, image));
    let backend = HeadlessChromiumBackend::with_binary(None);
    let exe = std::env::current_exe().unwrap();
    let (process, _its_pipe) = ChromeProcessGuard::spawn(&exe, &["--list".to_owned()]).unwrap();
    let tab = HeadlessTab {
        process,
        cdp,
        session_id: "session".into(),
        target_id: "target".into(),
        url: "about:blank".into(),
        document_seq: 0,
        viewport: DEFAULT_VIEWPORT,
        console: vec![],
        network: vec![],
        in_flight: HashSet::new(),
        observer_installed: false,
        favicon_wait: FaviconWaitLimits::DEFAULT,
    };
    lock(&backend.state).tabs.insert("tab".into(), tab);
    (backend, worker)
}

#[test]
fn cdp_inputs_are_observed_in_snapshots_and_capture_metadata() {
    let (backend, worker) = tab_fixture();
    let doc = backend
        .navigate("tab", "https://fixture.invalid/page")
        .unwrap();
    assert_eq!(
        backend.document("tab").unwrap().document_id,
        doc.document_id
    );
    assert_eq!(doc.origin, "https://fixture.invalid");
    backend.click("tab", "field").unwrap();
    backend.type_text("tab", "field", "sample").unwrap();
    assert_eq!(
        backend.snapshot("tab").unwrap()[0].value.as_deref(),
        Some("sample")
    );
    backend.type_text("tab", "field", "").unwrap();
    assert_eq!(
        backend.snapshot("tab").unwrap()[0].value.as_deref(),
        Some("")
    );
    backend.select("tab", "plan", "basic").unwrap();
    let viewport = Viewport {
        width: 80,
        height: 40,
        scale_factor: 2,
        mobile: true,
    };
    backend.set_viewport("tab", &viewport).unwrap();
    for appearance in [Appearance::Light, Appearance::Dark, Appearance::System] {
        backend.set_appearance("tab", appearance).unwrap();
    }
    let info = backend.screenshot("tab").unwrap();
    let capture = backend.capture_screenshot_png("tab").unwrap();
    assert_eq!(capture.png_bytes, [1, 2, 3]);
    assert_eq!((info.width, info.height, info.bytes), (160, 80, 3));
    assert_eq!(info.digest, hex::encode(Sha256::digest(&capture.png_bytes)));
    assert!(backend
        .evaluate_json("tab", "throw")
        .unwrap_err()
        .message
        .contains("evaluation failed"));
    backend.close_tab("tab");
    assert!(backend.document("tab").is_err());
    let calls = worker.join().unwrap();
    let appearances: Vec<_> = calls
        .iter()
        .filter(|cmd| cmd["method"] == "Emulation.setEmulatedMedia")
        .map(|c| &c["params"]["features"][0]["value"])
        .collect();
    assert_eq!(appearances, [&json!("light"), &json!("dark"), &json!("")]);
}

#[test]
fn console_network_and_document_events_are_scoped_to_the_attached_session() {
    let (backend, worker) = tab_fixture();
    let event = |method: &str, params: Value| CdpEvent {
        session_id: Some("session".into()),
        method: method.into(),
        params,
    };
    let mut foreign = event(
        "Page.frameNavigated",
        json!({"frame":{"url":"https://other.invalid"}}),
    );
    foreign.session_id = Some("another".into());
    let events = vec![
        event(
            "Runtime.consoleAPICalled",
            json!({
                "type":"assert",
                "args":[{"value":"count"},{"value":2},{"value":null},{"description":"done"}],
                "stackTrace":{"callFrames":[{"url":""},{"url":"https://fixture.invalid/app.js"}]}
            }),
        ),
        event(
            "Runtime.exceptionThrown",
            json!({"exceptionDetails":{"url":"https://fixture.invalid/crash.js","exception":{"description":"wrong type"}}}),
        ),
        event(
            "Runtime.exceptionThrown",
            json!({"exceptionDetails":{"text":"script failed","stackTrace":{"callFrames":[{"url":"https://fixture.invalid/stack.js"}]}}}),
        ),
        event(
            "Network.requestWillBeSent",
            json!({"requestId":"fav-auto","type":"Other","initiator":{"type":"other"},"request":{"method":"GET","url":"https://fixture.invalid/favicon.ico"}}),
        ),
        event(
            "Network.responseReceived",
            json!({"requestId":"fav-auto","type":"Other","response":{"url":"https://fixture.invalid/favicon.ico","status":404}}),
        ),
        event("Network.loadingFinished", json!({"requestId":"fav-auto"})),
        event(
            "Log.entryAdded",
            json!({"entry":{"level":"error","text":"Failed to load resource: the server responded with a status of 404 (Not Found)","url":"https://fixture.invalid/favicon.ico","networkRequestId":"fav-auto"}}),
        ),
        event(
            "Log.entryAdded",
            json!({"entry":{"level":"error","text":"Failed to load resource: the server responded with a status of 404 (Not Found)","url":"https://fixture.invalid/favicon.ico?v=1#icon"}}),
        ),
        event(
            "Log.entryAdded",
            json!({"entry":{"level":"error","text":"Failed to load resource: the server responded with a status of 404 (Not Found)","url":"https://fixture.invalid/missing.js"}}),
        ),
        event(
            "Log.entryAdded",
            json!({"entry":{"level":"warning","text":"slow request"}}),
        ),
        event(
            "Network.requestWillBeSent",
            json!({"type":"Document","requestId":"page"}),
        ),
        event(
            "Network.requestWillBeSent",
            json!({"type":"WebSocket","requestId":"socket"}),
        ),
        event(
            "Network.responseReceived",
            json!({"type":"Document","response":{"url":"https://fixture.invalid","status":201}}),
        ),
        event("Network.loadingFinished", json!({"requestId":"page"})),
        event(
            "Network.loadingFailed",
            json!({"requestId":"late","type":"Image","errorText":"missing"}),
        ),
        event(
            "Page.frameNavigated",
            json!({"frame":{"url":"https://fixture.invalid"}}),
        ),
        event(
            "Page.frameNavigated",
            json!({"frame":{"parentId":"root","url":"about:blank"}}),
        ),
        foreign,
    ];
    backend
        .with_tab("tab", |t| {
            t.ingest(events);
            assert!(t.in_flight.is_empty());
            Ok(())
        })
        .unwrap();
    let console = backend.console("tab").unwrap();
    assert_eq!(
        console
            .iter()
            .map(|e| (e.level.as_str(), e.text.as_str(), e.url.as_deref()))
            .collect::<Vec<_>>(),
        [
            (
                "error",
                "count 2 done",
                Some("https://fixture.invalid/app.js")
            ),
            (
                "error",
                "wrong type",
                Some("https://fixture.invalid/crash.js")
            ),
            (
                "error",
                "script failed",
                Some("https://fixture.invalid/stack.js")
            ),
            (
                "error",
                "Failed to load resource: the server responded with a status of 404 (Not Found)",
                Some("https://fixture.invalid/favicon.ico")
            ),
            (
                "error",
                "Failed to load resource: the server responded with a status of 404 (Not Found)",
                Some("https://fixture.invalid/favicon.ico?v=1#icon")
            ),
            (
                "error",
                "Failed to load resource: the server responded with a status of 404 (Not Found)",
                Some("https://fixture.invalid/missing.js")
            ),
            ("warning", "slow request", None)
        ]
    );
    let network = backend.network("tab").unwrap();
    assert_eq!(network.len(), 3);
    assert_eq!(
        (
            network[0].status,
            network[0].resource_type.as_str(),
            network[0].initiator_type.as_deref()
        ),
        (404, "other", Some("other"))
    );
    assert_eq!(
        (network[1].status, network[1].resource_type.as_str()),
        (201, "document")
    );
    assert_eq!(network[2].url, "failed:missing");
    assert_eq!(backend.document("tab").unwrap().document_id, "tab#doc1");
    drop(backend);
    assert_eq!(
        worker.join().unwrap().last().unwrap()["method"],
        "Browser.close"
    );
}

#[test]
fn response_log_preserves_the_method_of_its_request() {
    let (backend, worker) = tab_fixture();
    let event = |method: &str, params: Value| CdpEvent {
        method: method.into(),
        session_id: Some("session".into()),
        params,
    };
    backend.with_tab("tab",|t|{
        t.ingest(vec![
            event("Network.requestWillBeSent",json!({"requestId":"form","type":"Fetch","request":{"method":"POST","url":"https://fixture.invalid/form"}})),
            event("Network.responseReceived",json!({"requestId":"form","type":"Fetch","response":{"url":"https://fixture.invalid/form","status":201}}))]);
        Ok(())
    }).unwrap();
    let log = backend.network("tab").unwrap();
    drop(backend);
    worker.join().unwrap();
    assert_eq!(log[0].method, "POST");
}

#[test]
fn log_entry_resolves_url_from_network_request_id_and_drops_favicon_404() {
    let (backend, worker) = tab_fixture();
    let event = |method: &str, params: Value| CdpEvent {
        method: method.into(),
        session_id: Some("session".into()),
        params,
    };
    backend
        .with_tab("tab", |t| {
            t.ingest(vec![
                event(
                    "Network.requestWillBeSent",
                    json!({"requestId":"fav-1","type":"Other","initiator":{"type":"other"},"request":{"method":"GET","url":"https://fixture.invalid/favicon.ico"}}),
                ),
                event(
                    "Network.responseReceived",
                    json!({"requestId":"fav-1","type":"Other","response":{"url":"https://fixture.invalid/favicon.ico","status":404}}),
                ),
                event("Network.loadingFinished", json!({"requestId":"fav-1"})),
                // Even when Log.entryAdded omits `url` after loadingFinished, `networkRequestId`
                // resolves to the browser-initiated GET /favicon.ico 404 probe and is suppressed.
                event(
                    "Log.entryAdded",
                    json!({"entry":{"level":"error","text":"Failed to load resource: the server responded with a status of 404 (Not Found)","networkRequestId":"fav-1"}}),
                ),
                // App fetch to `/favicon.ico?app=1` (query + Fetch + script initiator) is NOT
                // the browser's automatic icon probe and MUST be kept.
                event(
                    "Network.requestWillBeSent",
                    json!({"requestId":"fav-fetch","type":"Fetch","initiator":{"type":"script"},"request":{"method":"GET","url":"https://fixture.invalid/favicon.ico?app=1"}}),
                ),
                event(
                    "Network.responseReceived",
                    json!({"requestId":"fav-fetch","type":"Fetch","response":{"url":"https://fixture.invalid/favicon.ico?app=1","status":404}}),
                ),
                event("Network.loadingFinished", json!({"requestId":"fav-fetch"})),
                event(
                    "Log.entryAdded",
                    json!({"entry":{"level":"error","text":"Failed to load resource: the server responded with a status of 404 (Not Found)","networkRequestId":"fav-fetch"}}),
                ),
                // Non-favicon 404 whose `url` is omitted resolves via `networkRequestId` and is kept.
                event(
                    "Network.requestWillBeSent",
                    json!({"requestId":"app-1","type":"Script","initiator":{"type":"parser"},"request":{"method":"GET","url":"https://fixture.invalid/missing.js"}}),
                ),
                event(
                    "Network.responseReceived",
                    json!({"requestId":"app-1","type":"Script","response":{"url":"https://fixture.invalid/missing.js","status":404}}),
                ),
                event("Network.loadingFinished", json!({"requestId":"app-1"})),
                event(
                    "Log.entryAdded",
                    json!({"entry":{"level":"error","text":"Failed to load resource: the server responded with a status of 404 (Not Found)","networkRequestId":"app-1"}}),
                ),
            ]);
            Ok(())
        })
        .unwrap();
    let console = backend.console("tab").unwrap();
    drop(backend);
    worker.join().unwrap();
    // All three entries resolve their URLs from `networkRequestId` and are retained for
    // visual_verify so declared `<link rel="icon">` checks decide whether `/favicon.ico` is ignored.
    assert_eq!(console.len(), 3, "{console:?}");
    assert_eq!(
        console[0].url.as_deref(),
        Some("https://fixture.invalid/favicon.ico")
    );
    assert_eq!(console[0].request_id.as_deref(), Some("fav-1"));
    assert_eq!(
        console[1].url.as_deref(),
        Some("https://fixture.invalid/favicon.ico?app=1")
    );
    assert_eq!(
        console[2].url.as_deref(),
        Some("https://fixture.invalid/missing.js")
    );
}

#[test]
fn log_entry_uses_real_http_status_and_keeps_favicon_500_with_404_in_query() {
    let (backend, worker) = tab_fixture();
    let event = |method: &str, params: Value| CdpEvent {
        method: method.into(),
        session_id: Some("session".into()),
        params,
    };
    backend
        .with_tab("tab", |t| {
            t.ingest(vec![
                // Real HTTP 500 for /favicon.ico?v=4041 must NOT be suppressed even though the
                // query string contains "404".
                event(
                    "Network.requestWillBeSent",
                    json!({"requestId":"fav-500","type":"Other","initiator":{"type":"other"},"request":{"method":"GET","url":"http://localhost/favicon.ico?v=4041"}}),
                ),
                event(
                    "Network.responseReceived",
                    json!({"requestId":"fav-500","type":"Other","response":{"url":"http://localhost/favicon.ico?v=4041","status":500}}),
                ),
                event("Network.loadingFinished", json!({"requestId":"fav-500"})),
                event(
                    "Log.entryAdded",
                    json!({"entry":{"level":"error","text":"GET http://localhost/favicon.ico?v=4041 returned HTTP 500","networkRequestId":"fav-500"}}),
                ),
                // Even without a Network.responseReceived event, query digits `?v=4041` must not
                // disguise an HTTP 500 as a 404.
                event(
                    "Log.entryAdded",
                    json!({"entry":{"level":"error","text":"GET http://localhost/favicon.ico?v=4041 returned HTTP 500","url":"http://localhost/favicon.ico?v=4041"}}),
                ),
                // A genuine browser-initiated GET /favicon.ico (no query) returning 404 IS suppressed.
                event(
                    "Network.requestWillBeSent",
                    json!({"requestId":"fav-404","type":"Other","initiator":{"type":"other"},"request":{"method":"GET","url":"http://localhost/favicon.ico"}}),
                ),
                event(
                    "Network.responseReceived",
                    json!({"requestId":"fav-404","type":"Other","response":{"url":"http://localhost/favicon.ico","status":404}}),
                ),
                event("Network.loadingFinished", json!({"requestId":"fav-404"})),
                event(
                    "Log.entryAdded",
                    json!({"entry":{"level":"error","text":"Failed to load resource: the server responded with a status of 404 (Not Found)","networkRequestId":"fav-404"}}),
                ),
            ]);
            Ok(())
        })
        .unwrap();
    let console = backend.console("tab").unwrap();
    let network = backend.network("tab").unwrap();
    drop(backend);
    worker.join().unwrap();
    assert_eq!(console.len(), 3, "{console:?}");
    assert!(console[0].text.contains("HTTP 500"));
    assert!(console[1].text.contains("HTTP 500"));
    assert_eq!(console[2].request_id.as_deref(), Some("fav-404"));
    assert_eq!(
        console[2].url.as_deref(),
        Some("http://localhost/favicon.ico")
    );
    assert!(network
        .iter()
        .any(|n| n.request_id.as_deref() == Some("fav-500") && n.status == 500));
    assert!(network
        .iter()
        .any(|n| n.request_id.as_deref() == Some("fav-404") && n.status == 404));
}

#[test]
fn log_entry_preserves_request_id_prevents_old_404_hiding_500_and_keeps_post_and_mixed() {
    let (backend, worker) = tab_fixture();
    let event = |method: &str, params: Value| CdpEvent {
        method: method.into(),
        session_id: Some("session".into()),
        params,
    };
    backend
        .with_tab("tab", |t| {
            // 1. Out-of-order in the same ingest batch: Log.entryAdded arrives BEFORE
            //    Network.requestWillBeSent / Network.responseReceived for browser-initiated
            //    GET /favicon.ico 404 -> dropped.
            t.ingest(vec![
                event(
                    "Log.entryAdded",
                    json!({"entry":{"level":"error","text":"Failed to load resource: the server responded with a status of 404 (Not Found)","networkRequestId":"fav-ooo"}}),
                ),
                event(
                    "Network.requestWillBeSent",
                    json!({"requestId":"fav-ooo","type":"Other","initiator":{"type":"other"},"request":{"method":"GET","url":"http://localhost/favicon.ico"}}),
                ),
                event(
                    "Network.responseReceived",
                    json!({"requestId":"fav-ooo","type":"Other","response":{"url":"http://localhost/favicon.ico","status":404}}),
                ),
            ]);

            // 2. Across separate ingest batches: Log.entryAdded with unknown networkRequestId
            //    retains `request_id` so visual_verify can reconcile when Network arrives later.
            t.ingest(vec![event(
                "Log.entryAdded",
                json!({"entry":{"level":"error","text":"Failed to load resource: the server responded with a status of 404 (Not Found)","networkRequestId":"fav-later"}}),
            )]);

            // 3. Prior /favicon.ico 404 MUST NOT suppress a later /favicon.ico HTTP 500 whose
            //    console entry arrives BEFORE its Network.responseReceived(500).
            t.ingest(vec![
                event(
                    "Network.requestWillBeSent",
                    json!({"requestId":"fav-500-new","type":"Other","initiator":{"type":"other"},"request":{"method":"GET","url":"http://localhost/favicon.ico"}}),
                ),
                event(
                    "Log.entryAdded",
                    json!({"entry":{"level":"error","text":"Failed to load resource: the server responded with a status of 500 (Internal Server Error)","url":"http://localhost/favicon.ico","networkRequestId":"fav-500-new"}}),
                ),
                event(
                    "Network.responseReceived",
                    json!({"requestId":"fav-500-new","type":"Other","response":{"url":"http://localhost/favicon.ico","status":500}}),
                ),
            ]);

            // 4. POST /favicon.ico 404, explicit favicon URL without network metadata yet, and
            //    mixed-failure messages MUST NOT be suppressed.
            t.ingest(vec![
                event(
                    "Network.requestWillBeSent",
                    json!({"requestId":"fav-post","type":"Fetch","initiator":{"type":"script"},"request":{"method":"POST","url":"http://localhost/favicon.ico"}}),
                ),
                event(
                    "Network.responseReceived",
                    json!({"requestId":"fav-post","type":"Fetch","response":{"url":"http://localhost/favicon.ico","status":404}}),
                ),
                event(
                    "Log.entryAdded",
                    json!({"entry":{"level":"error","text":"Failed to load resource: the server responded with a status of 404 (Not Found)","networkRequestId":"fav-post"}}),
                ),
                event(
                    "Log.entryAdded",
                    json!({"entry":{"level":"error","text":"GET /favicon.ico returned HTTP 404; GET /app.js returned HTTP 404"}}),
                ),
                event(
                    "Log.entryAdded",
                    json!({"entry":{"level":"error","text":"Failed to load resource: the server responded with a status of 404 (Not Found)","url":"http://localhost/favicon.ico","networkRequestId":"fav-pending-post"}}),
                ),
            ]);
            Ok(())
        })
        .unwrap();
    let console = backend.console("tab").unwrap();
    let network = backend.network("tab").unwrap();
    drop(backend);
    worker.join().unwrap();

    assert_eq!(console.len(), 6, "{console:?}");
    assert_eq!(console[0].request_id.as_deref(), Some("fav-ooo"));
    assert_eq!(
        console[0].url.as_deref(),
        Some("http://localhost/favicon.ico")
    );
    assert_eq!(console[1].request_id.as_deref(), Some("fav-later"));
    assert_eq!(console[1].url, None);
    assert!(console[2].text.contains("500"), "{console:?}");
    assert_eq!(console[3].request_id.as_deref(), Some("fav-post"));
    assert_eq!(
        console[3].url.as_deref(),
        Some("http://localhost/favicon.ico")
    );
    assert!(console[4].text.contains("/app.js"), "{console:?}");
    assert_eq!(console[5].request_id.as_deref(), Some("fav-pending-post"));
    assert!(
        network
            .iter()
            .any(|n| n.request_id.as_deref() == Some("fav-ooo")
                && n.initiator_type.as_deref() == Some("other")),
        "network entries must retain request_id and initiator_type: {network:?}"
    );
}

#[test]
fn screenshot_decode_errors_do_not_publish_a_capture() {
    for (image, hint) in [(json!({}), "data"), (json!({"data":"!"}), "invalid")] {
        let (backend, worker) = fixture_with_image(image);
        let err = backend.capture_screenshot_png("tab").unwrap_err();
        assert!(err.message.contains(hint), "{err}");
        assert_eq!(backend.document("tab").unwrap().url, "about:blank");
        drop(backend);
        worker.join().unwrap();
    }
}

#[test]
fn attaching_a_new_target_requires_both_cdp_identifiers() {
    for (results, reason) in [
        (vec![json!({})], "missing targetId"),
        (
            vec![json!({"targetId":"tab"}), json!({})],
            "missing sessionId",
        ),
    ] {
        let (mut client, mut peer) = TestPeer::pair();
        for (i, result) in results.into_iter().enumerate() {
            peer.send(&json!({"id":i+1,"result":result}));
        }
        assert!(attach_new_target(&mut client)
            .unwrap_err()
            .message
            .contains(reason));
    }
}

fn observer_tab_fixture(
    eval_responses: Vec<Value>,
) -> (HeadlessChromiumBackend, std::thread::JoinHandle<Vec<Value>>) {
    let (cdp, mut peer) = TestPeer::pair();
    let worker = std::thread::spawn(move || {
        let mut calls = Vec::new();
        let mut eval_iter = eval_responses.into_iter();
        let mut nav_seq = 0usize;
        let mut dropped_once = HashSet::new();
        while let Some(request) = peer.command() {
            let method = request["method"].as_str().unwrap();
            let params = &request["params"];
            let result = match method {
                "Page.navigate" => {
                    nav_seq += 1;
                    let lid = format!("loader-{nav_seq}");
                    let cid = 100 + nav_seq as i64;
                    peer.send(&json!({
                        "method": "Page.frameNavigated",
                        "sessionId": "session",
                        "params": {"frame": {"id": "frame-1", "url": params["url"], "loaderId": lid}}
                    }));
                    peer.send(&json!({
                        "method": "Runtime.executionContextCreated",
                        "sessionId": "session",
                        "params": {"context": {
                            "id": cid,
                            "name": DECLARED_ICONS_WORLD_NAME,
                            "auxData": {"isDefault": false, "frameId": "frame-1"}
                        }}
                    }));
                    peer.send(&json!({
                        "method": "Page.loadEventFired",
                        "sessionId": "session",
                        "params": {}
                    }));
                    json!({"frameId": "frame-1", "loaderId": lid})
                }
                "Runtime.evaluate" => {
                    let expr = params["expression"].as_str().unwrap();
                    if expr == DECLARED_ICONS_READ_JS {
                        let mut read = eval_iter.next().unwrap_or_else(
                            || json!({"result": {"value": {"ok": true, "urls": []}}}),
                        );
                        // What the browser does between the read's arrival and its answer.
                        if let Value::Array(events) = read["events_first"].take() {
                            for event in events {
                                peer.send(&event);
                            }
                        }
                        read
                    } else if expr == "window.location.href" {
                        json!({"result": {"value": Value::Null}})
                    } else {
                        json!({"result": {"value": true}})
                    }
                }
                "Network.loadNetworkResource" => {
                    let url = params["url"].as_str().unwrap();
                    let net_error = |name: &str| json!({"success": false, "netErrorName": name});
                    let resource = if url.contains("/found") {
                        json!({"success": true, "httpStatusCode": 200, "stream": "body-1"})
                    } else if url.contains("/refused") {
                        net_error("net::ERR_CONNECTION_REFUSED")
                    } else if url.contains("/no-name") {
                        net_error("net::ERR_NAME_NOT_RESOLVED")
                    } else if url.contains("/aborted") {
                        net_error("net::ERR_ABORTED")
                    } else if url.contains("/dropped")
                        || (url.contains("/flaky") && dropped_once.insert(url.to_owned()))
                    {
                        net_error("net::ERR_EMPTY_RESPONSE")
                    } else if url.contains("/flaky-found") {
                        json!({"success": true, "httpStatusCode": 200})
                    } else {
                        json!({
                            "success": false,
                            "httpStatusCode": 404,
                            "netErrorName": "net::ERR_HTTP_RESPONSE_CODE_FAILURE",
                        })
                    };
                    json!({ "resource": resource })
                }
                _ => json!({}),
            };
            peer.send(&json!({"id": request["id"], "result": result}));
            let done = method == "Browser.close";
            calls.push(request);
            if done {
                break;
            }
        }
        calls
    });
    let backend = HeadlessChromiumBackend::with_binary(None);
    let exe = std::env::current_exe().unwrap();
    let (process, _its_pipe) = ChromeProcessGuard::spawn(&exe, &["--list".to_owned()]).unwrap();
    let tab = HeadlessTab {
        process,
        cdp,
        session_id: "session".into(),
        target_id: "target".into(),
        url: "about:blank".into(),
        document_seq: 0,
        viewport: DEFAULT_VIEWPORT,
        console: vec![],
        network: vec![],
        in_flight: HashSet::new(),
        observer_installed: true,
        favicon_wait: FaviconWaitLimits::DEFAULT,
    };
    lock(&backend.state).tabs.insert("tab".into(), tab);
    (backend, worker)
}

#[test]
fn load_event_snapshots_declared_icons_and_preserves_them_after_dom_mutation() {
    let (backend, worker) = observer_tab_fixture(vec![
        // 1st read on Page.loadEventFired observes declared /favicon.ico.
        json!({"result": {"value": {"ok": true, "urls": ["http://127.0.0.1:8080/favicon.ico"]}}}),
        // 2nd read at collection time returns empty (simulating DOM removal/base mutation).
        json!({"result": {"value": {"ok": true, "urls": []}}}),
    ]);
    backend.navigate("tab", "http://127.0.0.1:8080/").unwrap();
    let snap = backend.declared_icon_urls("tab").unwrap();
    assert_eq!(snap.loader_id.as_deref(), Some("loader-1"));
    assert_eq!(snap.urls, vec!["http://127.0.0.1:8080/favicon.ico"]);
    drop(backend);
    worker.join().unwrap();
}

#[test]
fn load_event_eval_error_or_missing_observer_marks_loader_unknown_and_fails_closed() {
    for first_reply in [
        // JS exception during load-event snapshot
        json!({"exceptionDetails": {"text": "isolated eval failed"}}),
        // Missing pre-document observer
        json!({"result": {"value": {"ok": false, "missing_observer": true, "urls": []}}}),
        // Observer internal error
        json!({"result": {"value": {"ok": false, "urls": []}}}),
    ] {
        let (backend, worker) = observer_tab_fixture(vec![
            first_reply,
            // Even if a later collection-time read would return empty, loader-1 must stay unknown.
            json!({"result": {"value": {"ok": true, "urls": []}}}),
            // A subsequent navigation to loader-2 starts clean and succeeds.
            json!({"result": {"value": {"ok": true, "urls": []}}}),
            json!({"result": {"value": {"ok": true, "urls": []}}}),
        ]);
        backend.navigate("tab", "http://127.0.0.1:8080/").unwrap();
        let err = backend
            .declared_icon_urls("tab")
            .expect_err("earlier eval failure must fail closed rather than report no icons");
        assert!(
            err.message.contains("unknown"),
            "unexpected error for loader-1: {err}"
        );

        // Navigating to a new document (loader-2) must not stay poisoned by loader-1's failure.
        backend
            .navigate("tab", "http://127.0.0.1:8080/next")
            .unwrap();
        let snap2 = backend.declared_icon_urls("tab").unwrap();
        assert_eq!(snap2.loader_id.as_deref(), Some("loader-2"));
        assert!(snap2.urls.is_empty());

        drop(backend);
        worker.join().unwrap();
    }
}

#[test]
fn declared_icon_history_cap_overflow_marks_loader_unknown_and_fails_closed() {
    // 1. JS observer reporting overflow fails closed on declared_icon_urls.
    {
        let (backend, worker) = observer_tab_fixture(vec![
            json!({"result": {"value": {"ok": false, "overflowed": true, "urls": []}}}),
            json!({"result": {"value": {"ok": true, "urls": []}}}),
        ]);
        backend.navigate("tab", "http://127.0.0.1:8080/").unwrap();
        let err = backend
            .declared_icon_urls("tab")
            .expect_err("observer overflow must fail closed");
        assert!(err.message.contains("unknown"), "{err}");
        drop(backend);
        worker.join().unwrap();
    }

    // 2. Rust-side per-loader count cap (> MAX_DECLARED_ICONS_PER_LOADER) fails closed.
    {
        let many_urls: Vec<String> = (0..=MAX_DECLARED_ICONS_PER_LOADER)
            .map(|i| format!("http://127.0.0.1:8080/i{i}.ico"))
            .collect();
        let (backend, worker) = observer_tab_fixture(vec![
            json!({"result": {"value": {"ok": true, "urls": many_urls}}}),
            json!({"result": {"value": {"ok": true, "urls": []}}}),
        ]);
        backend.navigate("tab", "http://127.0.0.1:8080/").unwrap();
        let err = backend
            .declared_icon_urls("tab")
            .expect_err("count cap overflow must fail closed");
        assert!(err.message.contains("unknown"), "{err}");
        drop(backend);
        worker.join().unwrap();
    }

    // 3. Rust-side per-loader byte cap (> MAX_DECLARED_ICONS_BYTES_PER_LOADER) fails closed.
    {
        let huge = format!(
            "http://127.0.0.1:8080/{}.ico",
            "a".repeat(MAX_DECLARED_ICONS_BYTES_PER_LOADER + 1)
        );
        let (backend, worker) = observer_tab_fixture(vec![
            json!({"result": {"value": {"ok": true, "urls": [huge]}}}),
            json!({"result": {"value": {"ok": true, "urls": []}}}),
        ]);
        backend.navigate("tab", "http://127.0.0.1:8080/").unwrap();
        let err = backend
            .declared_icon_urls("tab")
            .expect_err("byte cap overflow must fail closed");
        assert!(err.message.contains("unknown"), "{err}");
        drop(backend);
        worker.join().unwrap();
    }
}

/// A page whose icons read as `read` in a browser that never requests an icon, so what is logged
/// comes from the backend's own check.
fn page_that_replaced_icons(
    read: Value,
) -> (HeadlessChromiumBackend, std::thread::JoinHandle<Vec<Value>>) {
    let (backend, worker) = observer_tab_fixture(vec![read; 4]);
    // No icon request is coming from this browser: don't wait for one.
    lock(&backend.state)
        .tabs
        .get_mut("tab")
        .unwrap()
        .favicon_wait
        .per_request = Duration::from_millis(500);
    backend.navigate("tab", "http://127.0.0.1:8080/").unwrap();
    (backend, worker)
}

/// As Chrome logs an icon of its own whose server refuses the connection or has no address. An
/// aborted request (a navigation) says nothing about the icon, and a URL that isn't http(s) is
/// never requested.
#[test]
fn a_replaced_icon_whose_server_cannot_be_reached_is_logged() {
    let icon = |name: &str| format!("http://127.0.0.1:8080/{name}");
    let icons = [
        icon("refused.ico"),
        icon("no-name.ico"),
        icon("aborted.ico"),
        "file:///etc/hosts".to_owned(),
    ];
    let (backend, worker) = page_that_replaced_icons(json!({"result": {"value": {
        "ok": true, "urls": icons, "since_load": icons, "live": [],
    }}}));
    let logged = backend
        .console("tab")
        .unwrap()
        .into_iter()
        .map(|e| (e.text, e.url.unwrap()))
        .collect::<Vec<_>>();
    let failed = |error: &str| format!("Failed to load resource: {error}");
    assert_eq!(
        logged,
        [
            (failed("net::ERR_CONNECTION_REFUSED"), icon("refused.ico")),
            (failed("net::ERR_NAME_NOT_RESOLVED"), icon("no-name.ico")),
        ]
    );
    drop(backend);
    let requested = worker
        .join()
        .unwrap()
        .into_iter()
        .filter(|c| c["method"] == "Network.loadNetworkResource")
        .count();
    assert_eq!(requested, 4, "the aborted one twice, never the file: URL");
}

/// Chrome asks a second time for an icon of its own whose connection ended without an answer, and
/// logs it if that ends the same way. `Network.loadNetworkResource` asks once.
#[test]
fn a_replaced_icon_whose_connection_was_dropped_is_requested_again() {
    let icon = |name: &str| format!("http://127.0.0.1:8080/{name}");
    let icons = [
        icon("before.ico"),
        icon("flaky.ico"),
        icon("flaky-found.ico"),
        icon("dropped.ico"),
        icon("after.ico"),
    ];
    let (backend, worker) = page_that_replaced_icons(json!({"result": {"value": {
        "ok": true, "urls": icons, "since_load": icons, "live": [],
    }}}));
    let logged = backend
        .console("tab")
        .unwrap()
        .into_iter()
        .map(|e| (e.text, e.url.unwrap()))
        .collect::<Vec<_>>();
    let failed = |error: &str| format!("Failed to load resource: {error}");
    let not_found = failed("the server responded with a status of 404");
    assert_eq!(
        logged,
        [
            (not_found.clone(), icon("before.ico")),
            (not_found.clone(), icon("flaky.ico")),
            (failed("net::ERR_EMPTY_RESPONSE"), icon("dropped.ico")),
            (not_found, icon("after.ico")),
        ]
    );
    drop(backend);
    let requested = worker
        .join()
        .unwrap()
        .into_iter()
        .filter(|c| c["method"] == "Network.loadNetworkResource")
        .map(|c| c["params"]["url"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    let twice = |name: &str| requested.iter().filter(|u| **u == icon(name)).count() == 2;
    assert!(twice("flaky.ico") && twice("flaky-found.ico") && twice("dropped.ico"));
    assert_eq!(requested.len(), 8, "the others once: {requested:?}");
}

/// An icon whose request Chrome canceled has no result, whether the page still declares it or not.
/// Without one, Chrome's automatic `/favicon.ico` is left alone.
#[test]
fn an_icon_whose_request_chrome_canceled_on_the_same_page_is_checked_once() {
    for (declared, live, expected) in [
        (vec![FAVICON], vec![FAVICON], 1),
        (vec![FAVICON], vec![], 1),
        (vec![], vec![], 0),
    ] {
        let (backend, worker) = page_that_replaced_icons(json!({"result": {"value": {
            "ok": true, "urls": declared, "since_load": declared, "live": live,
        }}}));
        let ingest = |events: Vec<Event>| {
            let events = events
                .into_iter()
                .map(|(method, params)| CdpEvent {
                    method: method.to_owned(),
                    params,
                    session_id: Some("session".to_owned()),
                })
                .collect();
            lock(&backend.state)
                .tabs
                .get_mut("tab")
                .unwrap()
                .ingest(events);
        };
        ingest(vec![icon_asked_by("loader-1"), icon_canceled()]);
        let name = format!("declared {declared:?}, live {live:?}");
        assert_eq!(backend.console("tab").unwrap().len(), expected, "{name}");
        assert_eq!(backend.console("tab").unwrap().len(), expected, "{name}");
        // Its page's replacement doesn't bring it up again.
        ingest(vec![next_document()]);
        assert_eq!(backend.console("tab").unwrap().len(), expected, "{name}");
        drop(backend);
        worker.join().unwrap();
    }
}

#[test]
fn icons_replaced_before_chrome_asked_for_them_are_checked_once() {
    let icon = |name: &str| format!("http://127.0.0.1:8080/{name}");
    let read = json!({"result": {"value": {
        "ok": true,
        "urls": [icon("before-load.ico"), icon("missing.ico"), icon("found.ico"), icon("now.ico")],
        "since_load": [icon("missing.ico#a"), icon("missing.ico"), icon("found.ico"), icon("now.ico")],
        "live": [icon("now.ico")],
    }}});
    let (backend, worker) = page_that_replaced_icons(read);
    let logged = |entries: Vec<ConsoleEntry>| {
        entries
            .into_iter()
            .map(|e| (e.level, e.url.unwrap()))
            .collect::<Vec<_>>()
    };
    let missing = vec![("error".to_owned(), icon("missing.ico"))];
    assert_eq!(logged(backend.console("tab").unwrap()), missing);
    assert_eq!(logged(backend.console("tab").unwrap()), missing, "once");
    let network = backend.network("tab").unwrap();
    assert_eq!(network.len(), 1, "{network:?}");
    assert_eq!(
        (network[0].url.as_str(), network[0].status),
        (icon("missing.ico").as_str(), 404)
    );
    assert_eq!(network[0].loader_id.as_deref(), Some("loader-1"));
    assert_eq!(
        network[0].request_id,
        backend.console("tab").unwrap()[0].request_id,
        "the console error names its request"
    );
    drop(backend);
    let calls = worker.join().unwrap();
    let requested = calls
        .iter()
        .filter(|c| c["method"] == "Network.loadNetworkResource")
        .map(|c| c["params"]["url"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        requested,
        [icon("missing.ico"), icon("found.ico")],
        "not the icon Chrome could never request, nor the one still declared"
    );
    let closed = calls.iter().filter(|c| c["method"] == "IO.close").count();
    assert_eq!(
        closed, 1,
        "the body Chrome holds for the found icon is let go"
    );
}

/// A browser event: its method and parameters.
type Event = (&'static str, Value);

/// The events of a page that declared `declared` (`None`: it could not be read), whose icon
/// request for `asked` Chrome sent, followed by `then`. Returns what the console and network logs
/// say afterwards, read twice, and the URLs the backend requested itself.
fn logs_after_an_icon_request(
    declared: Option<&[&str]>,
    asked: &str,
    then: Vec<Event>,
) -> (Vec<ConsoleEntry>, Vec<NetworkEntry>, Vec<String>) {
    let read = match declared {
        Some(urls) => json!({"result": {"value": {"ok": true, "urls": urls, "live": urls}}}),
        None => json!({"exceptionDetails": {"text": "the document is gone"}}),
    };
    let (backend, worker) = page_that_replaced_icons(read);
    let mut ask = icon_asked_by("loader-1");
    ask.1["request"]["url"] = json!(asked);
    let events = std::iter::once(ask)
        .chain(then)
        .map(|(method, params)| CdpEvent {
            method: method.to_owned(),
            params,
            session_id: Some("session".to_owned()),
        })
        .collect();
    lock(&backend.state)
        .tabs
        .get_mut("tab")
        .unwrap()
        .ingest(events);
    let first = backend.console("tab").unwrap();
    let console = backend.console("tab").unwrap();
    assert_eq!(first.len(), console.len(), "checked once: {console:?}");
    let network = backend.network("tab").unwrap();
    drop(backend);
    let requested = worker
        .join()
        .unwrap()
        .into_iter()
        .filter(|c| c["method"] == "Network.loadNetworkResource")
        .map(|c| c["params"]["url"].as_str().unwrap().to_owned())
        .collect();
    (console, network, requested)
}

const FAVICON: &str = "http://127.0.0.1:8080/favicon.ico";

fn next_document() -> Event {
    (
        "Page.frameNavigated",
        json!({"frame": {"id": "frame-1", "url": "http://127.0.0.1:8080/clean", "loaderId": "loader-next"}}),
    )
}

fn icon_response(id: &str, loader: &str, status: u16) -> Event {
    (
        "Network.responseReceived",
        json!({
            "requestId": id, "loaderId": loader, "type": "Other",
            "response": {"url": FAVICON, "status": status, "statusText": ""},
        }),
    )
}

fn icon_console_error(id: &str) -> Event {
    (
        "Log.entryAdded",
        json!({"entry": {
            "level": "error", "source": "network", "networkRequestId": id, "url": FAVICON,
            "text": "Failed to load resource: the server responded with a status of 404 (Not Found)",
        }}),
    )
}

fn icon_canceled() -> Event {
    (
        "Network.loadingFailed",
        json!({"requestId": "icon", "type": "Other", "canceled": true, "errorText": "net::ERR_ABORTED"}),
    )
}

fn icon_finished(id: &str) -> Event {
    ("Network.loadingFinished", json!({"requestId": id}))
}

/// Chrome reports nothing more about an icon request once another document has replaced the one
/// that asked. The next document's own request for the same URL, whose 404 is harmless when that
/// document declares no icon, must not stand in for it.
#[test]
fn an_icon_whose_page_was_replaced_before_the_answer_is_logged_for_that_page() {
    let own_probe = || {
        let ask = json!({
            "requestId": "probe", "loaderId": "loader-next", "type": "Other",
            "initiator": {"type": "other"}, "request": {"method": "GET", "url": FAVICON},
        });
        vec![
            next_document(),
            ("Network.requestWillBeSent", ask),
            icon_response("probe", "loader-next", 404),
            icon_console_error("probe"),
            icon_finished("probe"),
        ]
    };
    let cases = [
        ("in flight", vec![next_document()]),
        (
            "canceled, then replaced",
            vec![icon_canceled(), next_document()],
        ),
        (
            "replaced, then canceled",
            vec![next_document(), icon_canceled()],
        ),
        (
            "answered, but its console error was lost",
            vec![icon_response("icon", "loader-1", 404), next_document()],
        ),
        ("the next page asks for the same icon", own_probe()),
    ];
    for (name, then) in cases {
        let (console, network, requested) =
            logs_after_an_icon_request(Some(&[FAVICON]), FAVICON, then);
        assert_eq!(requested, [FAVICON], "{name}");
        let error = console
            .iter()
            .find(|e| {
                e.request_id
                    .as_deref()
                    .is_some_and(|id| id.starts_with("tamma-icon-check-"))
            })
            .unwrap_or_else(|| panic!("{name}: {console:?}"));
        assert_eq!(error.level, "error", "{name}");
        assert_eq!(error.url.as_deref(), Some(FAVICON), "{name}");
        let entry = network
            .iter()
            .find(|n| n.request_id == error.request_id)
            .unwrap();
        assert_eq!(entry.status, 404, "{name}");
        assert_eq!(entry.loader_id.as_deref(), Some("loader-1"), "{name}");
    }
}

/// Chrome asks for `/favicon.ico` by itself, so for a page that was never read that URL doesn't
/// show that the page declared it. Any other URL does.
#[test]
fn a_replaced_page_that_was_never_read_has_only_a_declared_icon_checked() {
    let (console, _, requested) = logs_after_an_icon_request(None, FAVICON, vec![next_document()]);
    assert!(requested.is_empty(), "{requested:?}");
    assert!(console.is_empty(), "{console:?}");

    let other = "http://127.0.0.1:8080/other.ico";
    let (console, _, requested) = logs_after_an_icon_request(None, other, vec![next_document()]);
    assert_eq!(requested, [other]);
    assert_eq!(console.len(), 1, "{console:?}");
}

fn icon_asked_by(loader: &str) -> Event {
    (
        "Network.requestWillBeSent",
        json!({
            "requestId": "icon", "loaderId": loader, "type": "Other",
            "initiator": {"type": "other"}, "request": {"method": "GET", "url": FAVICON},
        }),
    )
}

/// After a click, one batch of events can hold the load of a page without an icon, Chrome's
/// automatic request and the commit of the page it redirects to. The read that the load asks for
/// then reaches the last page, and the one before is never read.
#[test]
fn a_page_without_an_icon_replaced_in_the_batch_of_its_load_is_not_blamed() {
    let (backend, worker) =
        page_that_replaced_icons(json!({"result": {"value": {"ok": true, "urls": []}}}));
    let batch = vec![
        (
            "Page.frameNavigated",
            json!({"frame": {"id": "frame-1", "url": "http://127.0.0.1:8080/b", "loaderId": "loader-b"}}),
        ),
        ("Page.loadEventFired", json!({})),
        icon_asked_by("loader-b"),
        next_document(),
    ];
    let events = batch
        .into_iter()
        .map(|(method, params)| CdpEvent {
            method: method.to_owned(),
            params,
            session_id: Some("session".to_owned()),
        })
        .collect();
    {
        let mut state = lock(&backend.state);
        let tab = state.tabs.get_mut("tab").unwrap();
        tab.ingest(events);
        let tracker = &tab.process.request_methods;
        assert!(tracker.has_snapshotted_loader("loader-next"));
        assert!(!tracker.has_snapshotted_loader("loader-b"), "never read");
        assert_eq!(tracker.unanswered_icons.len(), 1);
    }
    let console = backend.console("tab").unwrap();
    assert!(console.is_empty(), "{console:?}");
    drop(backend);
    worker.join().unwrap();
}

/// In `navigate`, a page without an icon can be replaced between its load and the read, which
/// then fails.
#[test]
fn a_page_without_an_icon_replaced_before_its_read_is_not_blamed() {
    let events = [icon_asked_by("loader-1"), next_document()].map(
        |(method, params)| json!({"method": method, "sessionId": "session", "params": params}),
    );
    let (backend, worker) = observer_tab_fixture(vec![json!({
        "events_first": events,
        "exceptionDetails": {"text": "Cannot find context with specified id"},
    })]);
    // No answer and no other request is coming from this browser: don't wait for one.
    lock(&backend.state)
        .tabs
        .get_mut("tab")
        .unwrap()
        .favicon_wait
        .per_request = Duration::from_millis(500);
    backend.navigate("tab", "http://127.0.0.1:8080/").unwrap();
    {
        let mut state = lock(&backend.state);
        let tracker = &state.tabs.get_mut("tab").unwrap().process.request_methods;
        assert!(tracker.is_declared_icons_unknown(Some("loader-1")));
        assert_eq!(tracker.current_loader_id.as_deref(), Some("loader-next"));
        assert_eq!(tracker.unanswered_icons.len(), 1);
    }
    let console = backend.console("tab").unwrap();
    assert!(console.is_empty(), "{console:?}");
    drop(backend);
    worker.join().unwrap();
}

/// What must not be asked for again: Chrome's automatic `/favicon.ico` request of a page that
/// declares no icon, an icon whose result is in the logs, and one its own page still waits for.
#[test]
fn only_an_unanswered_declared_icon_of_a_replaced_page_is_checked() {
    let cases: [(&str, &[&str], Vec<Event>, usize); 5] = [
        ("automatic request", &[], vec![next_document()], 0),
        (
            "found before the next page",
            &[FAVICON],
            vec![
                icon_response("icon", "loader-1", 200),
                icon_finished("icon"),
                next_document(),
            ],
            0,
        ),
        (
            "found after the next page",
            &[FAVICON],
            vec![next_document(), icon_response("icon", "loader-1", 200)],
            0,
        ),
        (
            "Chrome's own console error, after the next page",
            &[FAVICON],
            vec![
                next_document(),
                icon_response("icon", "loader-1", 404),
                icon_console_error("icon"),
            ],
            1,
        ),
        ("canceled, same page", &[FAVICON], vec![icon_canceled()], 0),
    ];
    for (name, declared, then, errors) in cases {
        let (console, _, requested) = logs_after_an_icon_request(Some(declared), FAVICON, then);
        assert!(requested.is_empty(), "{name}: {requested:?}");
        assert_eq!(console.len(), errors, "{name}: {console:?}");
    }
}

/// A new visit starts with empty logs, so it must not bring up an earlier visit's icons.
#[test]
fn a_new_visit_forgets_the_icons_earlier_pages_lost() {
    let (backend, worker) = page_that_replaced_icons(json!({"result": {"value": {
        "ok": true, "urls": [FAVICON], "live": [FAVICON],
    }}}));
    lock(&backend.state)
        .tabs
        .get_mut("tab")
        .unwrap()
        .process
        .request_methods
        .keep_unanswered("icon".to_owned(), FAVICON.to_owned(), "earlier".to_owned());
    backend.navigate("tab", "http://127.0.0.1:8080/2").unwrap();
    assert!(backend.console("tab").unwrap().is_empty());
    drop(backend);
    worker.join().unwrap();
}
