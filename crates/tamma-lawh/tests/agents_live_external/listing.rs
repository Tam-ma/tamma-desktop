use super::*;

#[test]
fn listing_tracks_grant_and_revocation_within_its_workspace() {
    let h = H::new();
    let ws = h.team("alice", "room");
    let other = h.personal("alice");
    let project = h.project("alice", &ws, "docs", json!({}));
    let list = |ws: &str| {
        h.call(
            "alice",
            "lawh.agent_pair",
            json!({"workspace":ws,"action":"list"}),
        )["agents"]
            .clone()
    };
    assert_eq!(list(&ws), json!([]));
    let agent = Agent::new(9);
    pair(&h, &ws, &agent, &["docs"], &["reply", "read"]);
    let active = list(&ws);
    assert_eq!(active.as_array().unwrap().len(), 1);
    let row = &active[0];
    assert_eq!(row["keyId"], agent.key_id);
    assert_eq!(row["displayName"], "ci-bot");
    assert_eq!(row["sponsor"], "alice");
    assert_eq!(row["projects"], json!([project]));
    let mut scopes: Vec<String> = serde_json::from_value(row["scopes"].clone()).unwrap();
    scopes.sort();
    assert_eq!(scopes, ["read", "reply"]);
    assert_eq!(row["state"], "active");
    assert_eq!(list(&other), json!([]));
    h.call(
        "alice",
        "lawh.agent_pair",
        json!({"workspace":ws,"action":"revoke","key_id":agent.key_id}),
    );
    let mut expected = active;
    expected[0]["state"] = json!("revoked");
    assert_eq!(list(&ws), expected);
}
