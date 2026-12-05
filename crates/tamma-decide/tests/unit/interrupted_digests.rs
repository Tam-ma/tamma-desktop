use super::*;

#[test]
fn interrupted_digest_updates_can_be_persisted_and_replaced() {
    let live = Digests::with_key([1; 32]);
    let saved = Digests::with_key([2; 32]).to_file();
    let stop = std::panic::catch_unwind(|| {
        let _write = live.state.write().unwrap();
        panic!("interrupted before publishing digest state")
    });
    assert!(stop.is_err());
    assert!(live.register(DigestKind::Username, "sample-user"));
    assert_eq!(live.len(), 1);
    let restored = Digests::from_file(&live.to_file()).unwrap();
    assert_eq!(restored.lookup("sample-user"), Some(DigestKind::Username));
    assert!(live.reset_from_and_register(&saved, [(DigestKind::Username, "other-user")]));
    assert_eq!(live.lookup("sample-user"), None);
    assert_eq!(live.lookup("other-user"), Some(DigestKind::Username));
}
