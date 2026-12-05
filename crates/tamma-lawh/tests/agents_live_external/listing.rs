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

#[test]
fn ambiguous_workspace_slug_requires_an_id_and_malformed_rpc_fails_before_dispatch() {
    let h = H::new();
    let a = h.team("alice", "team");
    let b = h.team("bob", "team");
    h.member("bob", &b, "alice", "admin");
    let err = h.lawh.resolve_workspace("alice", Some("team")).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Invalid);
    for id in [&a, &b] {
        assert_eq!(
            h.lawh
                .resolve_workspace("alice", Some(id))
                .unwrap()
                .tenant_id,
            *id
        );
    }
    for (name, p, reason) in [
        ("lawh.unknown", json!({}), "unknown method"),
        ("lawh.pages", json!({"workspace":2}), "must be strings"),
    ] {
        assert!(h.err("alice", name, p).message.contains(reason));
    }
}

#[test]
fn invalid_ticket_encodings_have_one_public_error() {
    let h = H::new();
    for text in ["!.AA", "e30.!", "ew.AA"] {
        assert_eq!(
            h.lawh
                .live_attach(text, "tenant", "project")
                .unwrap_err()
                .code,
            "LAWH.LIVE.TICKET_INVALID"
        );
    }
    assert!(validate_origin("https://[::1", FetchMode::Local, false).is_err());
}

#[test]
fn duplicate_pairing_and_nonsponsor_revocation_preserve_the_active_agent() {
    let h = H::new();
    let ws = h.team("alice", "room");
    h.member("alice", &ws, "bob", "viewer");
    let agent = Agent::new(3);
    let req = json!({"workspace":ws,"action":"request","key_id":agent.key_id,"secret_digest":agent.digest()});
    let code = h.call("alice", "lawh.agent_pair", req.clone())["connectCode"].clone();
    assert_eq!(
        h.err("alice", "lawh.agent_pair", req).kind,
        ErrorKind::Conflict
    );
    let approve = json!({"workspace":ws,"action":"approve","code":code,"projects":["default"],"scopes":["read"]});
    let conn = rusqlite::Connection::open(h.lawh.config().dir.join("lawh.sqlite")).unwrap();
    conn.execute(
        "UPDATE agent_pairings SET secret_digest='bad' WHERE key_id=?1",
        [&agent.key_id],
    )
    .unwrap();
    assert_eq!(
        h.err("alice", "lawh.agent_pair", approve.clone()).message,
        "stored digest"
    );
    conn.execute(
        "UPDATE agent_pairings SET secret_digest=?1 WHERE key_id=?2",
        [&agent.digest(), &agent.key_id],
    )
    .unwrap();
    h.call("alice", "lawh.agent_pair", approve);
    assert_eq!(
        h.err(
            "bob",
            "lawh.agent_pair",
            json!({"workspace":ws,"action":"revoke","key_id":agent.key_id})
        )
        .kind,
        ErrorKind::Forbidden
    );
    assert_eq!(
        h.call(
            "alice",
            "lawh.agent_pair",
            json!({"workspace":ws,"action":"list"})
        )["agents"][0]["state"],
        "active"
    );
}
