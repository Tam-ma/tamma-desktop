//! D10-5: agent pairing and revocation, live tickets and fences, durable cursors and the
//! external Lawh connector.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::net::IpAddr;

use common::*;
use serde_json::{json, Value};
use tamma_lawh::agents::format_credential;
use tamma_lawh::cursor::{CursorScope, CursorStore, Mode};
use tamma_lawh::external::{check_resolved, may_follow_redirect, validate_origin, FetchMode};
use tamma_lawh::ErrorKind;

struct Agent {
    key_id: String,
    secret: String,
}

impl Agent {
    fn new(n: u8) -> Agent {
        Agent {
            key_id: format!("agentkey{n:02}aa"),
            secret: format!("s3cr3t-{}-{}", n, "q".repeat(24)),
        }
    }
    fn digest(&self) -> String {
        sha_hex(self.secret.as_bytes())
    }
}

/// Pairs an agent: request + human approval. Returns the credential.
fn pair(h: &H, ws: &str, agent: &Agent, projects: &[&str], scopes: &[&str]) -> String {
    let req = h.call("alice", "lawh.agent_pair", json!({"workspace": ws, "action": "request", "key_id": agent.key_id, "secret_digest": agent.digest(), "display_name": "ci-bot"}));
    let code = req["connectCode"].as_str().unwrap().to_owned();
    h.call("alice", "lawh.agent_pair", json!({"workspace": ws, "action": "approve", "code": code, "projects": projects, "scopes": scopes}));
    format_credential(
        req["tenantShort"].as_str().unwrap(),
        &agent.key_id,
        &agent.secret,
    )
}

#[test]
fn pairing_scope_and_revoke() {
    let h = H::new();
    let ws = h.team("alice", "acme");
    h.project("alice", &ws, "p1", json!({}));
    h.project("alice", &ws, "p2", json!({}));
    h.publish(
        "alice",
        &ws,
        "p2",
        "private",
        &page("x", &[]),
        json!([decision("d", "Q", &["a"])]),
    );
    let agent = Agent::new(1);
    let req = h.call("alice", "lawh.agent_pair", json!({"workspace": ws, "action": "request", "key_id": agent.key_id, "secret_digest": agent.digest()}));
    let code = req["connectCode"].as_str().unwrap().to_owned();
    // The code cannot be redeemed in another workspace.
    let personal = h.personal("alice");
    let e = h.err("alice", "lawh.agent_pair", json!({"workspace": personal, "action": "approve", "code": code, "projects": ["default"], "scopes": ["read"]}));
    assert_eq!(e.kind, ErrorKind::NotFound);
    h.call("alice", "lawh.agent_pair", json!({"workspace": ws, "action": "approve", "code": code, "projects": ["p1"], "scopes": ["read", "reply", "publish"]}));
    // Duplicate approval fails.
    assert!(h.lawh.call("lawh.agent_pair", "alice", json!({"workspace": ws, "action": "approve", "code": code, "projects": ["p1"], "scopes": ["read"]})).is_err());
    let cred = format_credential(
        req["tenantShort"].as_str().unwrap(),
        &agent.key_id,
        &agent.secret,
    );
    // Scoped publish works only in granted projects.
    h.call("anyone", "lawh.publish", json!({"agent_key": cred, "project": "p1", "page": "bot", "title": "Bot", "files": [{"path": "index.html", "content": page("bot", &[])}]}));
    assert_eq!(h.err("anyone", "lawh.publish", json!({"agent_key": cred, "project": "p2", "page": "bot", "title": "Bot", "files": [{"path": "index.html", "content": "x"}]})).kind, ErrorKind::NotFound);
    let pages = h.call("anyone", "lawh.pages", json!({"agent_key": cred}));
    assert_eq!(pages["total"], 1);
    // Agent-originated events are skipped by default listeners.
    let ev = h.call(
        "alice",
        "lawh.events",
        json!({"workspace": ws, "project": "p1", "replay": true}),
    );
    assert!(ev["events"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["actorKind"] != "agent"));
    let ev = h.call(
        "alice",
        "lawh.events",
        json!({"workspace": ws, "project": "p1", "replay": true, "include_agent": true}),
    );
    assert!(ev["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["actorKind"] == "agent"));
    // Cross-class: agent keys cannot answer decisions or administer.
    let d = h.call(
        "alice",
        "lawh.decisions",
        json!({"workspace": ws, "project": "p2", "page": "private"}),
    )["decisions"][0]
        .clone();
    let e = h.err("anyone", "lawh.decision_answer", json!({"agent_key": cred, "decision_id": d["decisionId"], "revision": 1, "option_id": "a", "expected_seq": 0}));
    assert!(matches!(
        e.kind,
        ErrorKind::NotFound | ErrorKind::Unauthenticated
    ));
    assert_eq!(
        h.err("anyone", "lawh.inbox", json!({"agent_key": cred}))
            .code,
        "LAWH.AUTH.CREDENTIAL_CLASS"
    );
    // Wrong secret, rerouted tenant short and a mismatched workspace are the same 401.
    let wrong = format_credential(
        req["tenantShort"].as_str().unwrap(),
        &agent.key_id,
        &"w".repeat(30),
    );
    let other_short = h.call(
        "carol",
        "lawh.agent_pair",
        json!({"action": "request", "key_id": "carolkey01", "secret_digest": "a".repeat(64)}),
    )["tenantShort"]
        .as_str()
        .unwrap()
        .to_owned();
    let rerouted = format_credential(&other_short, &agent.key_id, &agent.secret);
    for bad in [wrong, rerouted] {
        let e = h.err("anyone", "lawh.pages", json!({"agent_key": bad}));
        assert_eq!(
            (e.kind, e.code),
            (ErrorKind::Unauthenticated, "LAWH.AUTH.INVALID")
        );
    }
    assert_eq!(
        h.err(
            "anyone",
            "lawh.pages",
            json!({"agent_key": cred, "workspace": personal})
        )
        .kind,
        ErrorKind::Unauthenticated
    );
    // Revocation is immediate.
    h.call(
        "alice",
        "lawh.agent_pair",
        json!({"workspace": ws, "action": "revoke", "key_id": agent.key_id}),
    );
    assert_eq!(
        h.err("anyone", "lawh.pages", json!({"agent_key": cred}))
            .kind,
        ErrorKind::Unauthenticated
    );
}

#[test]
fn sponsor_removal_stops_agent_mid_flight() {
    let h = H::new();
    let ws = h.team("alice", "acme");
    h.member("alice", &ws, "bob", "admin");
    let agent = Agent::new(2);
    let req = h.call("bob", "lawh.agent_pair", json!({"workspace": ws, "action": "request", "key_id": agent.key_id, "secret_digest": agent.digest()}));
    h.call("bob", "lawh.agent_pair", json!({"workspace": ws, "action": "approve", "code": req["connectCode"], "projects": ["default"], "scopes": ["read", "publish"]}));
    let cred = format_credential(
        req["tenantShort"].as_str().unwrap(),
        &agent.key_id,
        &agent.secret,
    );
    let body = page("up", &[]);
    let s = h.call("x", "lawh.publish_start", json!({"agent_key": cred, "page": "up", "title": "Up", "files": [{"path": "index.html", "size": body.len(), "sha256": sha_hex(body.as_bytes())}]}));
    h.member("alice", &ws, "bob", "none");
    let e = h.err("x", "lawh.publish_upload", json!({"agent_key": cred, "upload_id": s["uploadId"], "path": "index.html", "content": body}));
    assert_eq!(
        (e.kind, e.code),
        (ErrorKind::Unauthenticated, "LAWH.AGENT.SPONSOR_REVOKED")
    );
}

#[test]
fn live_route_and_revocation() {
    let h = H::new();
    let a = h.team("alice", "acme");
    let b = h.team("carol", "acme");
    let pa = h.project("alice", &a, "site", json!({}));
    let pb = h.project("carol", &b, "site", json!({}));
    let agent = Agent::new(3);
    let cred = pair(&h, &a, &agent, &["site"], &["read"]);
    let t = h.call(
        "x",
        "lawh.live_ticket",
        json!({"agent_key": cred, "project": "site"}),
    );
    let ticket = t["ticket"].as_str().unwrap().to_owned();
    assert!(t["objectName"].as_str().unwrap().contains(&pa));
    // Forged routes: other tenant, other project.
    assert!(h.lawh.live_attach(&ticket, &b, &pb).is_err());
    assert!(h.lawh.live_attach(&ticket, &a, &pb).is_err());
    // Tampered signature.
    let mut forged = ticket.clone();
    let last = forged.pop().unwrap();
    forged.push(if last == 'A' { 'B' } else { 'A' });
    assert!(h.lawh.live_attach(&forged, &a, &pa).is_err());
    let att = h.lawh.live_attach(&ticket, &a, &pa).unwrap();
    // Single use.
    assert!(h.lawh.live_attach(&ticket, &a, &pa).is_err());
    h.publish("alice", &a, "site", "p", &page("p", &[]), json!([]));
    assert!(h.lawh.live_hint(&att).unwrap().unwrap() >= 2);
    // Revocation fences existing attachments before the next dispatch (also after
    // hibernation: a rehydrated attachment carries the same generation).
    h.call(
        "alice",
        "lawh.agent_pair",
        json!({"workspace": a, "action": "revoke", "key_id": agent.key_id}),
    );
    let rehydrated: tamma_lawh::live::Attachment = att.clone();
    assert_eq!(h.lawh.live_hint(&rehydrated).unwrap(), None);
    assert!(!h.lawh.live_may_dispatch(&att).unwrap());
    // Expired tickets fail.
    let t2 = h.call(
        "alice",
        "lawh.live_ticket",
        json!({"workspace": a, "project": "site"}),
    );
    h.advance(61_000);
    assert!(h
        .lawh
        .live_attach(t2["ticket"].as_str().unwrap(), &a, &pa)
        .is_err());
}

#[test]
fn cursor_and_receipt_replay() {
    let dir = tempfile::tempdir().unwrap();
    let store = CursorStore::new(dir.path()).unwrap();
    let scope = |mode: Mode, tenant: &str, filter: &str| CursorScope {
        server: "local".into(),
        tenant: tenant.into(),
        project: "site".into(),
        agent: "k1".into(),
        mode,
        filter: filter.into(),
    };
    let wait = store.lock(&scope(Mode::Wait, "tn_a", "default")).unwrap();
    assert_eq!(
        store
            .lock(&scope(Mode::Wait, "tn_a", "default"))
            .unwrap_err()
            .code,
        "LAWH.CURSOR.LOCKED"
    );
    let listen = store.lock(&scope(Mode::Listen, "tn_a", "default")).unwrap();
    let other_tenant = store.lock(&scope(Mode::Wait, "tn_b", "default")).unwrap();
    let other_filter = store.lock(&scope(Mode::Wait, "tn_a", "decisions")).unwrap();
    let events: Vec<(i64, Value)> = (6..=9)
        .map(|s| (s, json!({"eventId": format!("e{s}")})))
        .collect();
    let mut fetch = |after: i64| Ok(events.iter().filter(|(s, _)| *s > after).cloned().collect());
    // Missing cursor initializes from the authorized head.
    let mut seen = Vec::new();
    let n = wait
        .consume(5, &mut fetch, &mut |s, _| {
            seen.push(s);
            if s == 7 {
                Err("handler crashed".into())
            } else {
                Ok(())
            }
        })
        .unwrap();
    assert_eq!((n, wait.read().unwrap()), (1, Some(6)));
    // Redelivery after the failure: handlers dedupe by event id.
    let n = wait
        .consume(5, &mut fetch, &mut |s, _| {
            seen.push(s);
            Ok(())
        })
        .unwrap();
    assert_eq!((n, wait.read().unwrap()), (3, Some(9)));
    assert_eq!(seen, vec![6, 7, 7, 8, 9]);
    for c in [&listen, &other_tenant, &other_filter] {
        assert_eq!(c.read().unwrap(), None, "scopes are independent");
    }
    // Lock release on drop (process exit releases it too).
    drop(wait);
    let again = store.lock(&scope(Mode::Wait, "tn_a", "default")).unwrap();
    assert_eq!(again.read().unwrap(), Some(9));
}

#[test]
fn external_origin_policy() {
    let ok = |o: &str, m, p| validate_origin(o, m, p).is_ok();
    assert!(ok("https://lawh.example.com", FetchMode::Hosted, false));
    assert_eq!(
        validate_origin("https://LAWH.example.com:8443/", FetchMode::Hosted, false).unwrap(),
        "https://lawh.example.com:8443"
    );
    for bad in [
        "http://lawh.example.com",
        "https://user:pw@lawh.example.com",
        "https://lawh.example.com/path",
        "https://lawh.example.com?q",
        "https://127.0.0.1",
        "https://10.1.2.3",
        "https://169.254.169.254",
        "https://[::1]",
        "https://[fe80::1]",
        "https://[fd00::1]",
        "https://localhost",
        "https://metadata.google.internal",
        "https://100.64.0.1",
        "https://intranet",
    ] {
        assert!(!ok(bad, FetchMode::Hosted, false), "{bad}");
    }
    assert!(
        !ok("https://10.1.2.3", FetchMode::Local, false),
        "private needs explicit opt-in"
    );
    assert!(ok("https://10.1.2.3", FetchMode::Local, true));
    assert!(
        !ok("https://lawh.example.com", FetchMode::Hosted, true),
        "hosted cannot opt into private"
    );
    let private: IpAddr = "169.254.169.254".parse().unwrap();
    let public: IpAddr = "93.184.216.34".parse().unwrap();
    assert!(
        check_resolved(&[public, private], FetchMode::Hosted, false).is_err(),
        "rebinding to metadata"
    );
    assert!(check_resolved(&[public], FetchMode::Hosted, false).is_ok());
    assert!(!may_follow_redirect(
        "https://lawh.example.com",
        "https://lawh.example.com/x",
        true
    ));
    assert!(!may_follow_redirect(
        "https://lawh.example.com",
        "https://evil.example/x",
        false
    ));
    assert!(!may_follow_redirect(
        "https://lawh.example.com",
        "//evil.example/x",
        false
    ));
    assert!(may_follow_redirect(
        "https://lawh.example.com",
        "/next",
        false
    ));
}

#[test]
fn external_source_binding() {
    let h = H::new();
    let ws = h.team("alice", "acme");
    h.member("alice", &ws, "vic", "viewer");
    h.project("alice", &ws, "site", json!({}));
    h.publish(
        "alice",
        &ws,
        "site",
        "home",
        &page("home", &[]),
        json!([decision("d", "Q", &["a", "b"])]),
    );
    let link = |origin: &str| {
        h.lawh.call("lawh.external_link", "alice", json!({"workspace": ws, "origin": origin, "credential_ref": "vault:lawh-1", "project_map": {"ext-1": "site"}, "capabilities": ["pages.read", "admin.everything"]}))
    };
    let l1 = link("https://lawh-one.example").unwrap();
    assert_eq!(
        l1["capabilities"],
        json!(["pages.read"]),
        "unsupported capabilities are dropped"
    );
    let l2 = link("https://lawh-two.example").unwrap();
    assert_eq!(
        link("https://lawh-one.example").unwrap_err().code,
        "LAWH.EXTERNAL.ALREADY_LINKED"
    );
    // Credentials never enter the link record.
    let e = h.err("alice", "lawh.external_link", json!({"workspace": ws, "origin": "https://lawh-3.example", "credential_ref": synthetic_secret(), "project_map": {"x": "site"}}));
    assert_eq!(e.kind, ErrorKind::Invalid);
    assert_eq!(h.err("vic", "lawh.external_link", json!({"workspace": ws, "origin": "https://lawh-4.example", "credential_ref": "vault:x", "project_map": {"x": "site"}})).kind, ErrorKind::Forbidden);
    // Colliding external ids across two instances stay source-qualified.
    let items = json!([
        {"kind": "comment", "external_id": "42", "external_project": "ext-1", "page_slug": "home", "body": {"text": "from remote"}},
        {"kind": "answer", "external_id": "43", "external_project": "ext-1", "body": {"decision": "d", "option": "b"}},
        {"kind": "page", "external_id": "44", "external_project": "unmapped", "body": {}},
    ]);
    let r1 = h.call(
        "alice",
        "lawh.external_ingest",
        json!({"workspace": ws, "link_id": l1["linkId"], "items": items}),
    );
    assert_eq!(
        (r1["stored"].as_u64(), r1["rejected"].as_u64()),
        (Some(2), Some(1))
    );
    // Ingest needs manager on the mapped project (parity with external_link).
    let denied = h.call(
        "vic",
        "lawh.external_ingest",
        json!({"workspace": ws, "link_id": l1["linkId"], "items": items}),
    );
    assert_eq!(
        (denied["stored"].as_u64(), denied["rejected"].as_u64()),
        (Some(0), Some(3))
    );
    let r2 = h.call(
        "alice",
        "lawh.external_ingest",
        json!({"workspace": ws, "link_id": l2["linkId"], "items": items}),
    );
    assert_ne!(r1["sourceLabel"], r2["sourceLabel"]);
    let comments = h.call(
        "vic",
        "lawh.comments",
        json!({"workspace": ws, "project": "site", "page": "home"}),
    );
    let ext: Vec<&Value> = comments["comments"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["authorKind"] == "external")
        .collect();
    assert_eq!(ext.len(), 2);
    assert!(ext.iter().all(|c| c["untrusted"] == true
        && c["source"].as_str().unwrap().starts_with("ext:")
        && c["fromDecider"] == false));
    // External answers never settle local decisions.
    let d = h.call(
        "alice",
        "lawh.decisions",
        json!({"workspace": ws, "project": "site", "page": "home"}),
    )["decisions"][0]
        .clone();
    assert_eq!(
        (d["status"].as_str(), d["answerSeq"].as_i64()),
        (Some("open"), Some(0))
    );
    // Unlink revokes, cancels jobs and retires caches.
    let ctx = h.lawh.human_ctx("alice", Some(&ws)).unwrap();
    h.lawh
        .external_enqueue(&ctx, l1["linkId"].as_str().unwrap(), "sync")
        .unwrap();
    let u = h.call(
        "alice",
        "lawh.external_unlink",
        json!({"workspace": ws, "link_id": l1["linkId"]}),
    );
    assert_eq!(
        (
            u["cancelledJobs"].as_u64(),
            u["purgedItems"].as_u64(),
            u["retiredComments"].as_u64()
        ),
        (Some(1), Some(2), Some(1))
    );
    assert_eq!(
        h.lawh
            .external_item_count(&ctx, l1["linkId"].as_str().unwrap())
            .unwrap(),
        0
    );
    assert_eq!(
        h.err(
            "alice",
            "lawh.external_ingest",
            json!({"workspace": ws, "link_id": l1["linkId"], "items": []})
        )
        .kind,
        ErrorKind::NotFound
    );
    assert!(h
        .lawh
        .external_enqueue(&ctx, l1["linkId"].as_str().unwrap(), "sync")
        .is_err());
    // The second instance is unaffected and the origin can be relinked.
    assert_eq!(
        h.lawh
            .external_item_count(&ctx, l2["linkId"].as_str().unwrap())
            .unwrap(),
        2
    );
    link("https://lawh-one.example").unwrap();
}

#[path = "agents_live_external/listing.rs"]
mod listing;
