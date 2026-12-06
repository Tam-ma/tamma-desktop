//! D10-6: cross-tenant A/B isolation matrix. Two workspaces collide on workspace slug,
//! project slug, page slug, bytes, decision keys and search tokens. Every registered RPC
//! method is probed from tenant A against tenant B's resources; an uncovered method fails
//! the suite. Unknown and unauthorized resources must be indistinguishable.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;

use common::*;
use serde_json::{json, Value};
use tamma_lawh::publishers::TypedDocument;
use tamma_lawh::{ErrorKind, LawhError, METHODS};
use tamma_workflows::documents::examples::valid_example;
use tamma_workflows::documents::DocumentTypeKey;

struct Side {
    ws: String,
    project: String,
    page: String,
    decision: String,
    comment: String,
    upload: String,
    link: String,
    key_id: String,
    code: String,
}

fn seed(h: &H, owner: &str) -> Side {
    let ws = h.team(owner, "acme");
    let project = h.project(owner, &ws, "site", json!({}));
    let html = page("Home", &[("intro", "shared zebra token")]);
    let p = h.publish(
        owner,
        &ws,
        "site",
        "home",
        &html,
        json!([decision("ship", "Ship?", &["yes", "no"])]),
    );
    let page_id = p["pageId"].as_str().unwrap().to_owned();
    let decision = p["decisions"][0]["decisionId"].as_str().unwrap().to_owned();
    let comment = h.call(owner, "lawh.comment_post", json!({"workspace": ws, "project": "site", "page": "home", "section_id": "intro", "body": "c", "client_id": "c1"}))["commentId"].as_str().unwrap().to_owned();
    let body = page("pending", &[]);
    let upload = h.call(owner, "lawh.publish_start", json!({"workspace": ws, "project": "site", "page": "draft", "title": "d", "files": [{"path": "index.html", "size": body.len(), "sha256": sha_hex(body.as_bytes())}]}))["uploadId"].as_str().unwrap().to_owned();
    let link = h.call(owner, "lawh.external_link", json!({"workspace": ws, "origin": "https://lawh.example", "credential_ref": "vault:x", "project_map": {"e": "site"}}))["linkId"].as_str().unwrap().to_owned();
    let key_id = format!("{owner}key0001");
    let pending_key = format!("{owner}key0002");
    let r = h.call(owner, "lawh.agent_pair", json!({"workspace": ws, "action": "request", "key_id": key_id, "secret_digest": "b".repeat(64)}));
    h.call(owner, "lawh.agent_pair", json!({"workspace": ws, "action": "approve", "code": r["connectCode"], "projects": ["site"], "scopes": ["read"]}));
    let code = h.call(owner, "lawh.agent_pair", json!({"workspace": ws, "action": "request", "key_id": pending_key, "secret_digest": "c".repeat(64)}))["connectCode"].as_str().unwrap().to_owned();
    let d = TypedDocument {
        document_id: "doc-1".into(),
        document_type: "design".into(),
        schema_version: 1,
        revision: 1,
        digest: "sha256:x".into(),
        checkpoint: String::new(),
        title: None,
        body: valid_example(DocumentTypeKey::Design),
    };
    h.call(
        owner,
        "lawh.publish_document",
        json!({"workspace": ws, "project": "site", "page": "design", "document": d}),
    );
    h.call(owner, "lawh.gate_bind", json!({"workspace": ws, "project": "site", "page": "design", "decision_key": "acceptance", "workflow_id": "wf", "workflow_generation": 1, "bookmark_id": "bm", "task_id": "t", "task_revision": 0, "response_map": {"accept": "accept", "request_revision": "request_revision", "reject": "reject"}}));
    Side {
        ws,
        project,
        page: page_id,
        decision,
        comment,
        upload,
        link,
        key_id,
        code,
    }
}

fn same_shape(a: &LawhError, b: &LawhError) -> bool {
    a.kind == b.kind && a.code == b.code && a.message == b.message && a.data == b.data
}

#[test]
fn tenant_isolation_matrix_covers_every_route() {
    let h = H::new();
    let a = seed(&h, "alice");
    let b = seed(&h, "carol");
    assert_ne!(a.ws, b.ws);
    let unknown = h.err(
        "alice",
        "lawh.read",
        json!({"workspace": a.ws, "page": "pg_00000000000000000000000000"}),
    );
    let mut covered = BTreeSet::new();
    let mut deny = |method: &str, params: Value| {
        covered.insert(method.to_owned());
        let mut p = params;
        p["workspace"] = json!(a.ws);
        let e = h.err("alice", method, p);
        assert_eq!(e.kind, ErrorKind::NotFound, "{method}: {}", e.code);
        assert!(
            same_shape(&e, &unknown),
            "{method}: 404 must be indistinguishable"
        );
    };
    deny(
        "lawh.project_grant",
        json!({"project": b.project, "account": "alice", "level": "viewer"}),
    );
    deny(
        "lawh.publish",
        json!({"project": b.project, "page": "x", "title": "x", "files": [{"path": "index.html", "content": "x"}]}),
    );
    deny(
        "lawh.publish_start",
        json!({"project": b.project, "page": "x", "title": "x", "files": [{"path": "index.html", "size": 1, "sha256": "a".repeat(64)}]}),
    );
    deny(
        "lawh.publish_upload",
        json!({"upload_id": b.upload, "path": "index.html", "content": "x"}),
    );
    deny("lawh.publish_commit", json!({"upload_id": b.upload}));
    deny(
        "lawh.publish_document",
        json!({"project": b.project, "document": {"document_id": "d", "document_type": "prose", "digest": "x", "body": valid_example(DocumentTypeKey::Prose)}}),
    );
    deny("lawh.read", json!({"page": b.page}));
    deny("lawh.content_url", json!({"page": b.page}));
    deny("lawh.decisions", json!({"page": b.page}));
    deny(
        "lawh.decision_answer",
        json!({"decision_id": b.decision, "revision": 1, "option_id": "yes", "expected_seq": 0}),
    );
    deny("lawh.comments", json!({"page": b.page}));
    deny(
        "lawh.comment_post",
        json!({"page": b.page, "body": "x", "client_id": "z1"}),
    );
    deny(
        "lawh.comment_reply",
        json!({"comment_id": b.comment, "body": "x", "client_id": "z2"}),
    );
    deny("lawh.comment_resolve", json!({"comment_id": b.comment}));
    deny("lawh.comment_delete", json!({"comment_id": b.comment}));
    deny("lawh.events", json!({"project": b.project, "replay": true}));
    deny("lawh.live_ticket", json!({"project": b.project}));
    deny(
        "lawh.agent_pair",
        json!({"action": "revoke", "key_id": b.key_id}),
    );
    deny(
        "lawh.gate_bind",
        json!({"page": b.page, "decision_key": "ship", "workflow_id": "w", "workflow_generation": 1, "bookmark_id": "b", "task_id": "t", "task_revision": 0, "response_map": {"yes": "accept", "no": "reject"}}),
    );
    deny(
        "lawh.external_link",
        json!({"origin": "https://other.example", "credential_ref": "vault:y", "project_map": {"e": b.project}}),
    );
    deny(
        "lawh.external_ingest",
        json!({"link_id": b.link, "items": []}),
    );
    deny("lawh.external_unlink", json!({"link_id": b.link}));
    // B's pending connect code cannot be approved from A.
    covered.insert("lawh.agent_pair".into());
    assert_eq!(h.err("alice", "lawh.agent_pair", json!({"workspace": a.ws, "action": "approve", "code": b.code, "projects": ["site"], "scopes": ["read"]})).kind, ErrorKind::NotFound);
    // Workspace-addressed administration of B from A's account.
    for (method, params) in [
        (
            "lawh.member_set",
            json!({"workspace": b.ws, "account": "alice", "role": "admin"}),
        ),
        (
            "lawh.project_create",
            json!({"workspace": b.ws, "slug": "evil"}),
        ),
    ] {
        covered.insert(method.into());
        assert!(
            same_shape(&h.err("alice", method, params), &unknown),
            "{method}"
        );
    }
    // Listing routes return only tenant A.
    let mut listed = |method: &str, params: Value, forbidden: &[&str]| {
        covered.insert(method.to_owned());
        let mut p = params;
        p["workspace"] = json!(a.ws);
        let out = h.call("alice", method, p).to_string();
        for f in forbidden {
            assert!(!out.contains(f), "{method} leaked a tenant B identifier");
        }
    };
    listed("lawh.workspaces", json!({}), &[&b.ws]);
    listed("lawh.projects", json!({}), &[&b.project]);
    listed("lawh.pages", json!({"project": b.project}), &[&b.page]);
    listed("lawh.search", json!({"q": "zebra"}), &[&b.page, &b.project]);
    listed("lawh.inbox", json!({}), &[&b.decision]);
    listed("lawh.gates", json!({}), &[&b.page, &b.project]);
    listed("lawh.external_links", json!({}), &[&b.link]);
    listed("lawh.gc", json!({}), &[]);
    let s = h.call(
        "alice",
        "lawh.search",
        json!({"workspace": a.ws, "q": "zebra"}),
    );
    assert_eq!(s["total"], 1, "only tenant A home page matches");
    assert_eq!(s["results"][0]["pageId"], json!(a.page));
    // Account-level creation never grants B.
    covered.insert("lawh.workspace_create".into());
    let fresh = h.team("alice", "acme");
    assert_ne!(fresh, b.ws);
    // Same-tenant positive controls (the denials above are not vacuous).
    h.call(
        "carol",
        "lawh.read",
        json!({"workspace": b.ws, "page": b.page}),
    );
    h.call(
        "carol",
        "lawh.comments",
        json!({"workspace": b.ws, "page": b.page}),
    );
    h.call(
        "carol",
        "lawh.events",
        json!({"workspace": b.ws, "project": b.project, "replay": true}),
    );
    h.call(
        "carol",
        "lawh.live_ticket",
        json!({"workspace": b.ws, "project": b.project}),
    );
    let all: BTreeSet<String> = METHODS.iter().map(|m| (*m).to_owned()).collect();
    let missing: Vec<_> = all.difference(&covered).collect();
    assert!(missing.is_empty(), "uncovered routes: {missing:?}");
    // GC of A left B's objects readable.
    assert!(h.call(
        "carol",
        "lawh.read",
        json!({"workspace": b.ws, "page": b.page})
    )["content"]
        .as_str()
        .unwrap()
        .contains("zebra"));
    // Project-local sequences are independent.
    let ea = h.call(
        "alice",
        "lawh.events",
        json!({"workspace": a.ws, "project": a.project, "replay": true}),
    );
    let eb = h.call(
        "carol",
        "lawh.events",
        json!({"workspace": b.ws, "project": b.project, "replay": true}),
    );
    assert_eq!(ea["events"][0]["seq"], 1);
    assert_eq!(eb["events"][0]["seq"], 1);
    // `reading_room.*` aliases route to the same handlers.
    h.call("alice", "reading_room.inbox", json!({"workspace": a.ws}));
}

#[test]
fn signed_link_tampering_and_revocation() {
    let h = H::new();
    let a = seed(&h, "alice");
    let b = seed(&h, "carol");
    let url = h.call(
        "alice",
        "lawh.content_url",
        json!({"workspace": a.ws, "page": a.page}),
    );
    let token = url["token"].as_str().unwrap().to_owned();
    let read = |t: &str, tenant: &str, project: &str, page: &str, version: i64, path: &str| {
        h.lawh.read_content(tenant, project, page, version, path, t)
    };
    let (mime, bytes) = read(&token, &a.ws, &a.project, &a.page, 1, "index.html").unwrap();
    assert!(mime.starts_with("text/html") && String::from_utf8(bytes).unwrap().contains("zebra"));
    let nf = |r: Result<(String, Vec<u8>), LawhError>| {
        r.map(|_| ()).unwrap_err().kind == ErrorKind::NotFound
    };
    // Mutated coordinates.
    assert!(nf(read(
        &token,
        &b.ws,
        &a.project,
        &a.page,
        1,
        "index.html"
    )));
    assert!(nf(read(
        &token,
        &b.ws,
        &b.project,
        &b.page,
        1,
        "index.html"
    )));
    assert!(nf(read(
        &token,
        &a.ws,
        &b.project,
        &a.page,
        1,
        "index.html"
    )));
    assert!(nf(read(
        &token,
        &a.ws,
        &a.project,
        &a.page,
        2,
        "index.html"
    )));
    assert!(nf(read(
        &token,
        &a.ws,
        &a.project,
        &a.page,
        1,
        "missing.css"
    )));
    assert!(nf(read(
        &token,
        &a.ws,
        &a.project,
        &a.page,
        1,
        "../index.html"
    )));
    // Mutated token fields.
    let parts: Vec<&str> = token.split('.').collect();
    let expiry: i64 = parts[2].parse().unwrap();
    for t in [
        format!("v1.{}.{}.{}.{}", parts[1], expiry + 1, parts[3], parts[4]),
        format!(
            "v1.{}.{}.{}.{}",
            parts[1],
            parts[2],
            parts[3].parse::<i64>().unwrap() + 1,
            parts[4]
        ),
        format!(
            "v1.{}.{}.{}.{}",
            parts[1].parse::<i64>().unwrap() + 1,
            parts[2],
            parts[3],
            parts[4]
        ),
        format!(
            "v1.{}.{}.{}.{}",
            parts[1],
            parts[2],
            parts[3],
            "0".repeat(64)
        ),
        format!("v2.{}.{}.{}.{}", parts[1], parts[2], parts[3], parts[4]),
    ] {
        assert!(nf(read(&t, &a.ws, &a.project, &a.page, 1, "index.html")));
    }
    // B's valid token does not open A's coordinates.
    let tb = h.call(
        "carol",
        "lawh.content_url",
        json!({"workspace": b.ws, "page": b.page}),
    )["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(nf(read(&tb, &a.ws, &a.project, &a.page, 1, "index.html")));
    // At most four hours; expiry enforced with fake time.
    assert_eq!(
        h.err(
            "alice",
            "lawh.content_url",
            json!({"workspace": a.ws, "page": a.page, "ttl_ms": 4 * 3_600_000 + 1})
        )
        .kind,
        ErrorKind::Invalid
    );
    h.advance(4 * 3_600_000);
    assert!(nf(read(
        &token,
        &a.ws,
        &a.project,
        &a.page,
        1,
        "index.html"
    )));
    // Grant changes fence outstanding links; version revocation denies future reads.
    let fresh = h.call(
        "alice",
        "lawh.content_url",
        json!({"workspace": a.ws, "page": a.page}),
    )["token"]
        .as_str()
        .unwrap()
        .to_owned();
    read(&fresh, &a.ws, &a.project, &a.page, 1, "index.html").unwrap();
    h.member("alice", &a.ws, "bob", "viewer");
    assert!(nf(read(
        &fresh,
        &a.ws,
        &a.project,
        &a.page,
        1,
        "index.html"
    )));
    let fresh = h.call(
        "alice",
        "lawh.content_url",
        json!({"workspace": a.ws, "page": a.page}),
    )["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let ctx = h.lawh.human_ctx("alice", Some(&a.ws)).unwrap();
    h.lawh.revoke_version(&ctx, &a.page, 1).unwrap();
    assert!(nf(read(
        &fresh,
        &a.ws,
        &a.project,
        &a.page,
        1,
        "index.html"
    )));
    assert_eq!(
        h.err(
            "alice",
            "lawh.read",
            json!({"workspace": a.ws, "page": a.page})
        )
        .kind,
        ErrorKind::NotFound
    );
}

#[test]
fn identical_bytes_stay_independent_objects() {
    let h = H::new();
    let a = seed(&h, "alice");
    let b = seed(&h, "carol");
    let root = h.dir.path().join("lawh/objects/tenants");
    let list = |ws: &str| -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for sha in std::fs::read_dir(root.join(ws).join("blobs"))
            .unwrap()
            .flatten()
        {
            for obj in std::fs::read_dir(sha.path()).unwrap().flatten() {
                out.insert(obj.file_name().to_string_lossy().into_owned());
            }
        }
        out
    };
    let (oa, ob) = (list(&a.ws), list(&b.ws));
    assert!(!oa.is_empty() && oa.is_disjoint(&ob));
    let shas = |ws: &str| -> BTreeSet<String> {
        std::fs::read_dir(root.join(ws).join("blobs"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()
    };
    assert!(
        !shas(&a.ws).is_disjoint(&shas(&b.ws)),
        "fixtures really share bytes"
    );
    // Live tickets route to exactly one tenant/project.
    let t = h.call(
        "alice",
        "lawh.live_ticket",
        json!({"workspace": a.ws, "project": a.project}),
    );
    assert!(h
        .lawh
        .live_attach(t["ticket"].as_str().unwrap(), &b.ws, &b.project)
        .is_err());
}
