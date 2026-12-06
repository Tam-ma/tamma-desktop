use super::*;
use std::os::unix::net::UnixStream;

#[test]
fn command_response_is_correlated_and_interleaved_events_remain_available() {
    // CDP's framed stream needs only read, write, and read timeouts here. A local
    // socket pair supplies those operations without opening a listening port.
    let (socket, mut peer) = UnixStream::pair().unwrap();
    let mut client = CdpClient::from_test_socket(socket).unwrap();
    for message in [
        json!({"method":"Page.ready","sessionId":"test","params":{"ready":true}}),
        json!({"id":1,"result":{"title":"Ready"}}),
        json!({"id":2,"error":{"message":"tab closed"}}),
    ] {
        let payload = serde_json::to_vec(&message).unwrap();
        peer.write_all(&[0x81, u8::try_from(payload.len()).unwrap()])
            .unwrap();
        peer.write_all(&payload).unwrap();
    }
    let answer = client
        .send(Some("test"), "Page.inspect", json!({"url":"fixture"}))
        .unwrap();
    assert_eq!(answer, json!({"title":"Ready"}));
    let mut header = [0; 6];
    peer.read_exact(&mut header).unwrap();
    assert_eq!(header[0], 0x81);
    assert_ne!(header[1] & 0x80, 0);
    let mut payload = vec![0; usize::from(header[1] & 0x7f)];
    peer.read_exact(&mut payload).unwrap();
    for (i, b) in payload.iter_mut().enumerate() {
        *b ^= header[2 + i % 4];
    }
    let wire: Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(
        wire,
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
fn fragmented_event_survives_interleaved_ping_and_pong() {
    let (socket, mut peer) = UnixStream::pair().unwrap();
    let mut client = CdpClient::from_test_socket(socket).unwrap();
    let mut wire = Vec::new();
    for (opcode, body) in [
        (0x01, br#"{"method":"Page."#.as_slice()),
        (0x89, b"k"),
        (0x8a, b"ok"),
        (0x80, br#"loaded","sessionId":"test"}"#),
    ] {
        wire.extend([opcode, u8::try_from(body.len()).unwrap()]);
        wire.extend_from_slice(body);
    }
    peer.write_all(&wire).unwrap();
    let (matched, events) = client.wait_for_event("test", "Page.loaded", Duration::from_secs(1));
    assert!(matched);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].params, json!({}));
    let mut pong = [0; 7];
    peer.read_exact(&mut pong).unwrap();
    assert_eq!(&pong[..2], &[0x8a, 0x81]);
    assert_eq!(pong[6] ^ pong[2], b'k');
}

#[test]
fn cdp_endpoint_format_errors_distinguish_missing_and_invalid_ports() {
    for (endpoint, reason) in [
        ("ws://[::1", "IPv6"),
        ("ws://[::1]/page", "port missing"),
        ("ws://localhost/page", "port missing"),
        ("ws://127.0.0.1:xyz/page", "invalid CDP port"),
    ] {
        assert!(parse_loopback_ws_url(endpoint)
            .unwrap_err()
            .message
            .contains(reason));
    }
}

#[test]
fn commands_accept_an_empty_result_and_surface_decoding_and_disconnect_errors() {
    let (socket, mut peer) = UnixStream::pair().unwrap();
    let mut client = CdpClient::from_test_socket(socket).unwrap();
    let msg = br#"{"id":1}"#;
    peer.write_all(&[0x81, msg.len() as u8]).unwrap();
    peer.write_all(msg).unwrap();
    assert_eq!(
        client.send(None, "Page.enable", json!({})).unwrap(),
        json!({})
    );
    peer.write_all(&[0x81, 1, b'{']).unwrap();
    assert!(client
        .send(None, "Page.enable", json!({}))
        .unwrap_err()
        .message
        .contains("invalid JSON"));
    client.writer.shutdown(std::net::Shutdown::Write).unwrap();
    assert!(client
        .send(None, "Page.enable", json!({}))
        .unwrap_err()
        .message
        .contains("write failed"));
}

#[test]
fn connection_setup_reports_connect_and_header_read_errors() {
    let error = CdpClient::connect("ws://127.0.0.1:0/", Duration::ZERO)
        .err()
        .unwrap();
    assert!(error.message.contains("CDP connect failed"));
    let err = read_http_headers(&mut std::io::repeat(0).take(0)).unwrap_err();
    assert!(err.message.contains("closed during handshake"));
    struct Closed;
    impl Read for Closed {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::ConnectionReset.into())
        }
    }
    assert!(read_http_headers(&mut Closed)
        .unwrap_err()
        .message
        .contains("handshake read failed"));
    assert!(resolve_loopback("192.0.2.1", 80)
        .unwrap_err()
        .message
        .contains("did not resolve to loopback"));
    assert!(resolve_loopback("bad\0host", 80)
        .unwrap_err()
        .message
        .contains("resolve"));
}

#[test]
fn declared_frame_larger_than_the_limit_is_refused_before_a_body_is_read() {
    let (socket, _peer) = UnixStream::pair().unwrap();
    let mut client = CdpClient::from_test_socket(socket).unwrap();
    client.read_buf.extend_from_slice(&[0x81, 127]);
    client
        .read_buf
        .extend_from_slice(&(MAX_FRAME_BYTES as u64 + 1).to_be_bytes());
    assert!(client
        .try_pop_frame()
        .unwrap_err()
        .message
        .contains("size limit"));
}

#[test]
fn handshake_reports_a_writer_that_disconnects_before_or_during_flush() {
    struct BrokenWriter {
        before_flush: bool,
    }
    impl Write for BrokenWriter {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            if self.before_flush {
                Err(std::io::ErrorKind::BrokenPipe.into())
            } else {
                Ok(b.len())
            }
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }
    for (before_flush, stage) in [(true, "write"), (false, "flush")] {
        let err =
            write_upgrade_request(&mut BrokenWriter { before_flush }, "localhost", 80, "/tab")
                .unwrap_err();
        assert!(err.message.contains(&format!("handshake {stage} failed")));
    }
}

#[test]
fn socket_setup_stops_at_the_first_rejected_operation() {
    for (stop, stage) in [
        (0, "set_read_timeout"),
        (1, "set_write_timeout"),
        (2, "clone tcp stream"),
    ] {
        let next = std::cell::Cell::new(0);
        let step = || {
            let n = next.get();
            next.set(n + 1);
            if n == stop {
                Err(std::io::ErrorKind::PermissionDenied.into())
            } else {
                Ok(())
            }
        };
        let err = prepare_socket(step, step, step).unwrap_err();
        assert_eq!(err.kind, crate::ErrorKind::Internal);
        assert!(err.message.starts_with(stage));
        assert_eq!(next.get(), stop + 1);
    }
}
