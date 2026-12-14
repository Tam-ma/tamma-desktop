#![allow(clippy::unwrap_used)]

use super::*;

#[test]
fn command_response_is_correlated_and_interleaved_events_remain_available() {
    let (mut client, mut peer) = TestPeer::pair();
    peer.send(&json!({"method":"Page.ready","sessionId":"test","params":{"ready":true}}));
    peer.send(&json!({"id":1,"result":{"title":"Ready"}}));
    peer.send(&json!({"id":2,"error":{"message":"tab closed"}}));
    let answer = client
        .send(Some("test"), "Page.inspect", json!({"url":"fixture"}))
        .unwrap();
    assert_eq!(answer, json!({"title":"Ready"}));
    assert_eq!(
        peer.command().unwrap(),
        json!({"id":1,"method":"Page.inspect","params":{"url":"fixture"},"sessionId":"test"})
    );
    let (matched, events) = client.wait_for_event("test", "Page.ready", Duration::from_millis(1));
    assert!(matched);
    assert_eq!(events[0].params["ready"], true);
    assert!(client
        .send_with_timeout(None, "Page.inspect", json!({}), Duration::from_secs(1))
        .unwrap_err()
        .message
        .contains("tab closed"));
}

#[test]
fn a_message_split_across_writes_survives_a_wait_that_ends_in_the_middle() {
    let (mut client, mut peer) = TestPeer::pair();
    let message = br#"{"method":"Page.loadEventFired","sessionId":"s1","params":{}}"#;
    peer.raw(&message[..10]);
    assert!(client.drain_events(Duration::from_millis(20)).is_empty());
    peer.raw(&message[10..]);
    peer.raw(b"\0");
    let (matched, events) =
        client.wait_for_event("s1", "Page.loadEventFired", Duration::from_secs(5));
    assert!(matched, "{events:?}");
    // Two messages in one write are two messages.
    peer.raw(b"{\"method\":\"A.one\",\"sessionId\":\"s1\"}\0{\"method\":\"A.two\",\"sessionId\":\"s1\"}\0");
    let (matched, events) = client.wait_for_event("s1", "A.two", Duration::from_secs(5));
    assert!(matched);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].params, json!({}));
}

#[test]
fn commands_accept_an_empty_result_and_surface_decoding_and_disconnect_errors() {
    let (mut client, mut peer) = TestPeer::pair();
    peer.send(&json!({"id":1}));
    assert_eq!(
        client.send(None, "Page.enable", json!({})).unwrap(),
        json!({})
    );
    // A message that is not JSON is reported, and the next one still reads.
    peer.raw(b"{\0");
    assert!(client
        .send(None, "Page.enable", json!({}))
        .unwrap_err()
        .message
        .contains("invalid JSON"));
    peer.send(&json!({"id":3,"result":{"ok":true}}));
    assert_eq!(
        client.send(None, "Page.enable", json!({})).unwrap(),
        json!({"ok":true})
    );
    assert!(client
        .send_with_timeout(None, "Page.enable", json!({}), Duration::from_millis(30))
        .unwrap_err()
        .message
        .contains("timed out"));
    // The browser exits: its end closes, and both directions report it.
    drop(peer);
    // Usually the write fails at once. But other tests in this binary start processes, and a
    // child forked at this moment holds the pipe's read end until it execs, so the write can
    // land and the client then sees the browser's output end instead. Either is reported.
    let gone = client
        .send(None, "Page.enable", json!({}))
        .unwrap_err()
        .message;
    assert!(
        gone.contains("write failed") || gone.contains("closed while waiting"),
        "{gone}"
    );
    let (mut client, peer) = TestPeer::pair();
    let TestPeer { reader, writer } = peer;
    drop(writer);
    assert!(client
        .send(None, "Page.enable", json!({}))
        .unwrap_err()
        .message
        .contains("closed while waiting"));
    drop(reader);
}

#[test]
fn a_message_longer_than_the_limit_ends_the_connection() {
    let (from_browser, mut browser_writes) = std::io::pipe().unwrap();
    let (_browser_reads, to_browser) = std::io::pipe().unwrap();
    let mut client = CdpClient::with_limit(from_browser, to_browser, 16);
    // Exactly at the limit reads.
    browser_writes.write_all(b"{\"id\":1}        \0").unwrap();
    assert_eq!(client.send(None, "A.b", json!({})).unwrap(), json!({}));
    // One byte past it ends the connection, before the message is complete.
    browser_writes.write_all(&[b' '; 17]).unwrap();
    assert!(client
        .send(None, "A.b", json!({}))
        .unwrap_err()
        .message
        .contains("size limit"));
    assert!(client
        .send(None, "A.b", json!({}))
        .unwrap_err()
        .message
        .contains("closed"));
}

#[test]
fn a_reader_that_fails_or_is_interrupted_ends_or_keeps_the_connection() {
    struct Flaky(u8);
    impl Read for Flaky {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.0 += 1;
            match self.0 {
                1 => Err(std::io::ErrorKind::Interrupted.into()),
                2 => {
                    let msg = b"{\"id\":1}\0";
                    buf[..msg.len()].copy_from_slice(msg);
                    Ok(msg.len())
                }
                _ => Err(std::io::ErrorKind::ConnectionReset.into()),
            }
        }
    }
    let mut client = CdpClient::over_pipe(Flaky(0), std::io::sink());
    assert_eq!(client.send(None, "A.b", json!({})).unwrap(), json!({}));
    assert!(client
        .send(None, "A.b", json!({}))
        .unwrap_err()
        .message
        .contains("closed"));
}

/// Requests the preview origin's page sends get the origin's header on their way out, replacing
/// any of the same name the page set; other origins' (and other targets') requests go on
/// untouched. Paused requests are answered even while a command waits for its own reply.
#[test]
fn paused_requests_get_their_origins_header_and_no_other_does() {
    let (mut client, mut peer) = TestPeer::pair();
    peer.send(&json!({"id":1,"result":{}}));
    client
        .add_origin_header("s1", "http://127.0.0.1:4000", "X-Secret", "k")
        .unwrap();
    assert_eq!(
        peer.command().unwrap(),
        json!({"id":1,"method":"Fetch.enable","sessionId":"s1","params":{"patterns":[
            {"urlPattern":"http://127.0.0.1:4000/*","requestStage":"Request"}]}})
    );
    let paused = |id: &str, session: &str, url: &str| {
        json!({"method":"Fetch.requestPaused","sessionId":session,"params":{
            "requestId":id,"request":{"url":url,"headers":{"Accept":"*/*","x-secret":"page's"}}}})
    };
    peer.send(&paused("ours", "s1", "http://127.0.0.1:4000/app.js"));
    peer.send(&paused("other-port", "s1", "http://127.0.0.1:40001/x"));
    peer.send(&paused("other-tab", "s2", "http://127.0.0.1:4000/x"));
    peer.send(&json!({"id":2,"result":{"done":true}}));
    assert_eq!(
        client
            .send(Some("s1"), "Runtime.evaluate", json!({}))
            .unwrap(),
        json!({"done":true})
    );
    let sent: Vec<Value> = (0..4).map(|_| peer.command().unwrap()).collect();
    assert_eq!(sent[0]["method"], "Runtime.evaluate");
    assert_eq!(
        sent[1]["params"],
        json!({"requestId":"ours","headers":[
            {"name":"Accept","value":"*/*"},{"name":"X-Secret","value":"k"}]})
    );
    assert_eq!(sent[1]["method"], "Fetch.continueRequest");
    assert_eq!(sent[1]["sessionId"], "s1");
    assert_eq!(sent[2]["params"], json!({"requestId":"other-port"}));
    assert_eq!(sent[3]["params"], json!({"requestId":"other-tab"}));
    assert_eq!(sent[3]["sessionId"], "s2");
}

/// A write the browser's end refuses is reported as a failed write. Pinned with a writer that
/// always fails, so no other test's child process can hold a pipe open and change the outcome.
#[test]
fn a_refused_write_is_reported_as_a_failed_write() {
    struct Refuses;
    impl std::io::Write for Refuses {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut client = CdpClient::over_pipe(std::io::empty(), Refuses);
    let error = client
        .send(None, "Page.enable", json!({}))
        .unwrap_err()
        .message;
    assert!(error.contains("write failed"), "{error}");
}
