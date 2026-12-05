#![allow(clippy::unwrap_used)]

use super::*;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

// A local socket pair exercises the actual CDP framer. The peer only replies
// once it receives a command, so draining events cannot consume a future reply.
fn command(peer: &mut UnixStream) -> Option<Value> {
    let mut header = [0; 2];
    if peer.read_exact(&mut header).is_err() {
        return None;
    }
    assert_eq!(header[0], 0x81);
    let length = match header[1] & 0x7f {
        126 => {
            let mut b = [0; 2];
            peer.read_exact(&mut b).unwrap();
            usize::from(u16::from_be_bytes(b))
        }
        127 => panic!("unexpected large command"),
        len => usize::from(len),
    };
    let mut mask = [0; 4];
    peer.read_exact(&mut mask).unwrap();
    let mut body = vec![0; length];
    peer.read_exact(&mut body).unwrap();
    for (i, b) in body.iter_mut().enumerate() {
        *b ^= mask[i % 4];
    }
    Some(serde_json::from_slice(&body).unwrap())
}

fn send(peer: &mut UnixStream, msg: Value) {
    let bytes = serde_json::to_vec(&msg).unwrap();
    let mut frame = vec![0x81];
    if bytes.len() < 126 {
        frame.push(bytes.len() as u8)
    } else {
        frame.push(126);
        frame.extend_from_slice(&u16::try_from(bytes.len()).unwrap().to_be_bytes());
    }
    frame.extend(bytes);
    peer.write_all(&frame).unwrap();
}

fn serve(mut peer: UnixStream, image: Value) -> Vec<Value> {
    let mut calls = Vec::new();
    let mut text = String::new();
    while let Some(request) = command(&mut peer) {
        let method = request["method"].as_str().unwrap();
        let params = &request["params"];
        let result = match method {
            "Page.navigate" => {
                send(
                    &mut peer,
                    json!({"method":"Page.frameNavigated","sessionId":"session","params":{"frame":{"url":params["url"]}}}),
                );
                send(
                    &mut peer,
                    json!({"method":"Page.loadEventFired","sessionId":"session","params":{}}),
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
                    send(
                        &mut peer,
                        json!({"id":request["id"],"result":{"exceptionDetails":{"text":"evaluation failed"}}}),
                    );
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
        send(&mut peer, json!({"id":request["id"],"result":result}));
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
    let (client, peer) = UnixStream::pair().unwrap();
    let worker = std::thread::spawn(move || serve(peer, image));
    let backend = HeadlessChromiumBackend::with_binary(None);
    let process = ChromeProcessGuard::spawn(Path::new("/usr/bin/true"), &[]).unwrap();
    let tab = HeadlessTab {
        process,
        cdp: CdpClient::from_test_socket(client).unwrap(),
        session_id: "session".into(),
        target_id: "target".into(),
        url: "about:blank".into(),
        document_seq: 0,
        viewport: DEFAULT_VIEWPORT,
        console: vec![],
        network: vec![],
        in_flight: HashSet::new(),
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
            json!({"type":"assert","args":[{"value":"count"},{"value":2},{"value":null},{"description":"done"}]}),
        ),
        event(
            "Runtime.exceptionThrown",
            json!({"exceptionDetails":{"exception":{"description":"wrong type"}}}),
        ),
        event(
            "Runtime.exceptionThrown",
            json!({"exceptionDetails":{"text":"script failed"}}),
        ),
        event(
            "Log.entryAdded",
            json!({"entry":{"level":"warning","text":"missing icon 404","url":"https://fixture.invalid/favicon.ico"}}),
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
            .map(|e| (e.level.as_str(), e.text.as_str()))
            .collect::<Vec<_>>(),
        [
            ("error", "count 2 done"),
            ("error", "wrong type"),
            ("error", "script failed"),
            ("warning", "slow request")
        ]
    );
    let network = backend.network("tab").unwrap();
    assert_eq!(network.len(), 2);
    assert_eq!(
        (network[0].status, network[0].resource_type.as_str()),
        (201, "document")
    );
    assert_eq!(network[1].url, "failed:missing");
    assert_eq!(backend.document("tab").unwrap().document_id, "tab#doc1");
    drop(backend);
    assert_eq!(
        worker.join().unwrap().last().unwrap()["method"],
        "Browser.close"
    );
}

#[test]
#[ignore = "BUG: the browser network log reports POST responses as GET"]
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
        let (socket, mut peer) = UnixStream::pair().unwrap();
        let mut client = CdpClient::from_test_socket(socket).unwrap();
        for (i, result) in results.into_iter().enumerate() {
            send(&mut peer, json!({"id":i+1,"result":result}));
        }
        assert!(attach_new_target(&mut client)
            .unwrap_err()
            .message
            .contains(reason));
    }
}
