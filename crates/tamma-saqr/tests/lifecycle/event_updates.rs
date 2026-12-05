use super::*;

#[test]
fn event_updates_reach_the_session_reader_and_stop_on_close() {
    struct Events;
    impl CommandExecutor for Events {
        fn execute(&self, cmd: &RemoteCommand) -> tamma_saqr::Result<Value> {
            assert_eq!(cmd.method, "events.resume");
            assert_eq!(cmd.params, json!({"storeId":"s","after_seq":20}));
            Ok(json!({"storeId":"s","seq":21,"events":["published"]}))
        }
        fn cursor(&self) -> Option<(String, u64)> {
            Some(("s".into(), 21))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let device = DeviceKeys::generate();
    h.pair(&device);
    let mut session = h.session(&device).unwrap();
    let offline = session
        .seal_offline(
            "orc.prompt",
            json!({"text":"sample"}),
            &uuid::Uuid::now_v7().to_string(),
            h.now(),
            10000,
        )
        .unwrap();
    let frame = tamma_saqr::sealed::parse(&offline).unwrap();
    let body: Value =
        serde_json::from_slice(&frame.open(session.envelope_secret(), h.now()).unwrap()).unwrap();
    assert_eq!(body["params"]["text"], "sample");
    h.saqr.set_executor(Arc::new(Events));
    assert!(h
        .saqr
        .event_update(&session.session_id, "s", 21)
        .unwrap()
        .is_none());
    let (wire, store, seq) = h
        .saqr
        .event_update(&session.session_id, "s", 20)
        .unwrap()
        .unwrap();
    let received = session.read_reply(&wire, h.now()).unwrap();
    assert_eq!(
        received["result"],
        json!({"storeId":store,"seq":seq,"events":["published"]})
    );
    h.saqr.close_session(&session.session_id);
    assert_eq!(
        h.saqr
            .event_update(&session.session_id, "s", 20)
            .unwrap_err()
            .code,
        codes::SESSION_UNKNOWN
    );
}
