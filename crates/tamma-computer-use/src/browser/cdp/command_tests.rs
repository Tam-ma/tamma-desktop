use super::*;
use std::os::{fd::OwnedFd, unix::net::UnixStream};

#[test]
fn command_response_is_correlated_and_interleaved_events_remain_available() {
    // CDP's framed stream needs only read, write, and read timeouts here. A local
    // socket pair supplies those operations without opening a listening port.
    let (socket, mut peer) = UnixStream::pair().unwrap();
    let reader = TcpStream::from(OwnedFd::from(socket));
    let mut client = CdpClient {
        writer: reader.try_clone().unwrap(),
        reader,
        next_id: 1,
        events: VecDeque::new(),
        read_buf: vec![],
        assembled: vec![],
    };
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
