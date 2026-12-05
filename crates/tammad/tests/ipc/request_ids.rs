use super::*;

async fn ping(c: &mut Client, id: Option<Value>) {
    let mut request = json!({"jsonrpc":"2.0","method":"daemon.ping"});
    if let Some(id) = id {
        request["id"] = id;
    }
    let bytes = encode_json(&serde_json::to_vec(&request).unwrap()).unwrap();
    c.send_raw(&bytes).await.unwrap();
}

#[tokio::test]
async fn request_ids_are_echoed_and_invalid_ids_leave_the_session_usable() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    ping(&mut c, None).await;
    for id in [json!(false), json!([]), json!({})] {
        ping(&mut c, Some(id)).await;
        let r = c.read_response().await.unwrap();
        assert!(r.id.is_null());
        assert_eq!(r.error.unwrap().kind(), Some(ErrorCode::InvalidRequest));
    }
    for id in [json!(0), json!(-15), json!("invoice")] {
        ping(&mut c, Some(id.clone())).await;
        let r = c.read_response().await.unwrap();
        assert_eq!(r.id, id);
        assert_eq!(r.result.unwrap()["pong"], true);
    }
    daemon.shutdown().await;
}

#[tokio::test]
#[ignore = "BUG: an explicit JSON-RPC null request id is deserialized as an absent id and its reply is dropped"]
async fn a_request_with_an_explicit_null_id_receives_its_response() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    ping(&mut c, Some(Value::Null)).await;
    ping(&mut c, Some(json!("next"))).await;
    let r = c.read_response().await.unwrap();
    assert_eq!(r.id, Value::Null);
    assert_eq!(r.result.unwrap()["pong"], true);
    daemon.shutdown().await;
}
