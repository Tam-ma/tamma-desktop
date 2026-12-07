use super::*;

#[test]
fn removing_a_project_ranking_restores_the_global_order_after_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, events) = open(dir.path());
    add(&factory, &hub, "work", "claude", &["large", "small"]);
    let mut revision = 0;
    for (id, model, scope) in [
        ("wider", "large", json!({"role":"reviewer"})),
        (
            "local",
            "small",
            json!({"role":"reviewer","project":"shop"}),
        ),
    ] {
        let saved = hub
            .set_chain(spec(json!({"chain":{
                "id":id, "scope":scope, "entries":[{"instance_id":"work","model":model}]
            }})))
            .unwrap();
        revision = saved["revision"].as_u64().unwrap();
    }
    let route = |hub: &ProviderHub| {
        hub.effective_chain(spec(json!({"project_id":"shop","role":"reviewer"})))
    };
    let remove = |rev| hub.remove_chain(spec(json!({"chain_id":"local","expected_revision":rev})));
    assert!(remove(revision - 1).is_err());
    assert_eq!(route(&hub)["chain"]["id"], "local");
    let deleted = remove(revision).unwrap();
    assert_eq!(deleted, json!({"removed":true,"revision":revision+1}));
    assert_eq!(
        remove(revision + 1).unwrap(),
        json!({"removed":false,"revision":revision+1})
    );
    let messages = events.lock().unwrap();
    let removed: Vec<_> = messages
        .iter()
        .filter(|(kind, msg)| {
            kind == tamma_providers::events::CHAIN_UPDATED
                && msg["chainId"] == "local"
                && msg["chain"].is_null()
        })
        .collect();
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].1["revision"], revision + 1);
    drop(messages);
    drop(hub);
    let (_, reopened, _) = open(dir.path());
    let effective = route(&reopened);
    assert_eq!(effective["chain"]["id"], "wider");
    assert_eq!(effective["chain"]["entries"][0]["model"], "large");
}
