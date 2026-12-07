//! D10-1: workspace authority, tenant-local data, blob/key isolation, atomic publish and
//! recovery.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use serde_json::{json, Value};
use tamma_lawh::ErrorKind;

#[test]
fn workspace_authority() {
    let h = H::new();
    // Personal workspace provisioning is idempotent.
    let p1 = h.personal("alice");
    assert_eq!(h.personal("alice"), p1);
    let a = h.team("alice", "acme");
    let c = h.team("carol", "acme");
    assert_ne!(a, c);
    // Colliding slugs resolve only among joined workspaces.
    assert_eq!(
        h.call("alice", "lawh.projects", json!({"workspace": "acme"}))["projects"][0]["slug"],
        "default"
    );
    assert_eq!(
        h.err("bob", "lawh.projects", json!({"workspace": a})).kind,
        ErrorKind::NotFound
    );
    h.member("alice", &a, "bob", "decider");
    h.call("bob", "lawh.projects", json!({"workspace": a}));
    // Administrative authority stops at the selected workspace.
    let e = h.err(
        "alice",
        "lawh.member_set",
        json!({"workspace": c, "account": "alice", "role": "admin"}),
    );
    assert_eq!(e.kind, ErrorKind::NotFound);
    assert_eq!(
        h.err(
            "bob",
            "lawh.member_set",
            json!({"workspace": a, "account": "eve", "role": "viewer"})
        )
        .kind,
        ErrorKind::Forbidden
    );
    // Admins cannot touch the owner, peers or themselves; only the owner can.
    h.member("alice", &a, "ann", "admin");
    h.member("alice", &a, "abe", "admin");
    for (case, (target, role)) in [
        ("alice", "viewer"),
        ("alice", "none"),
        ("abe", "viewer"),
        ("abe", "none"),
        ("ann", "owner"),
        ("ann", "viewer"),
    ]
    .into_iter()
    .enumerate()
    {
        let e = h.err(
            "ann",
            "lawh.member_set",
            json!({"workspace": a, "account": target, "role": role}),
        );
        assert!(
            matches!(e.kind, ErrorKind::Forbidden | ErrorKind::Invalid),
            "admin case {case} was not refused"
        );
    }
    assert_eq!(
        h.err(
            "alice",
            "lawh.member_set",
            json!({"workspace": a, "account": "alice", "role": "admin"})
        )
        .kind,
        ErrorKind::Invalid
    );
    h.member("ann", &a, "dan", "manager");
    h.member("alice", &a, "abe", "none");
    // Personal workspaces have one fixed owner.
    assert_eq!(
        h.err(
            "alice",
            "lawh.member_set",
            json!({"workspace": p1, "account": "bob", "role": "viewer"})
        )
        .kind,
        ErrorKind::Invalid
    );
    // Revoking team A leaves bob's personal workspace and team B reachable.
    h.member("carol", &c, "bob", "viewer");
    h.member("alice", &a, "bob", "none");
    assert_eq!(
        h.err("bob", "lawh.projects", json!({"workspace": a})).kind,
        ErrorKind::NotFound
    );
    h.call("bob", "lawh.projects", json!({"workspace": c}));
    h.call("bob", "lawh.projects", json!({}));
    // Bob is now in only one "acme": the slug resolves unambiguously to carol's.
    let ws = h.call("bob", "lawh.workspaces", json!({}));
    assert_eq!(ws["workspaces"].as_array().unwrap().len(), 2);
}

#[test]
fn concurrent_commits_one_wins_and_receipts_replay() {
    let h = H::new();
    let ws = h.personal("alice");
    let v1 = h.call(
        "alice",
        "lawh.publish",
        json!({"workspace": ws, "page": "spec", "title": "Spec", "expected_base_version": 0,
        "files": [{"path": "index.html", "content": page("v1", &[])}]}),
    );
    assert_eq!(v1["version"], 1);
    let start = |body: &str| {
        let bytes = body.as_bytes();
        h.call(
            "alice",
            "lawh.publish_start",
            json!({"workspace": ws, "page": "spec", "title": "Spec", "expected_base_version": 1,
            "files": [{"path": "index.html", "size": bytes.len(), "sha256": sha_hex(bytes)}]}),
        )
    };
    let (b1, b2) = (page("left", &[]), page("right", &[]));
    let u1 = start(&b1)["uploadId"].as_str().unwrap().to_owned();
    let u2 = start(&b2)["uploadId"].as_str().unwrap().to_owned();
    h.call(
        "alice",
        "lawh.publish_upload",
        json!({"workspace": ws, "upload_id": u1, "path": "index.html", "content": b1}),
    );
    h.call(
        "alice",
        "lawh.publish_upload",
        json!({"workspace": ws, "upload_id": u2, "path": "index.html", "content": b2}),
    );
    assert_eq!(
        h.call(
            "alice",
            "lawh.publish_commit",
            json!({"workspace": ws, "upload_id": u1})
        )["version"],
        2
    );
    let e = h.err(
        "alice",
        "lawh.publish_commit",
        json!({"workspace": ws, "upload_id": u2}),
    );
    assert_eq!(
        (e.kind, e.code),
        (ErrorKind::Conflict, "LAWH.VERSION.CONFLICT")
    );
    assert_eq!(e.data.unwrap()["currentVersion"], 2);
    // Stale base at start is also a 409.
    assert_eq!(h.err("alice", "lawh.publish", json!({"workspace": ws, "page": "spec", "title": "x", "expected_base_version": 1, "files": [{"path": "index.html", "content": "x"}]})).kind, ErrorKind::Conflict);
    // Idempotent receipts.
    let req = json!({"workspace": ws, "page": "notes", "title": "Notes", "idempotency_key": "k-1", "files": [{"path": "index.html", "content": page("n", &[])}]});
    let first = h.call("alice", "lawh.publish", req.clone());
    let again = h.call("alice", "lawh.publish", req);
    assert_eq!(first["version"], again["version"]);
    assert_eq!(again["replayed"], true);
    let e = h.err("alice", "lawh.publish", json!({"workspace": ws, "page": "notes", "title": "Other", "idempotency_key": "k-1", "files": [{"path": "index.html", "content": "y"}]}));
    assert_eq!(e.code, "LAWH.RECEIPT.REUSED");
}

#[test]
fn manifest_policy_through_the_api() {
    let h = H::new();
    for (path, code) in [
        ("../escape.html", "LAWH.PATH.INVALID"),
        ("_lawh/bridge.js", "LAWH.PATH.INVALID"),
        ("index.exe", "LAWH.MIME.REJECTED"),
    ] {
        let e = h.err("alice", "lawh.publish", json!({"page": "p", "title": "t", "files": [{"path": "index.html", "content": "a"}, {"path": path, "content": "b"}]}));
        assert_eq!(e.code, code, "{path}");
    }
    let e = h.err("alice", "lawh.publish", json!({"page": "p", "title": "t", "files": [{"path": "index.html", "content": "a"}, {"path": "cafe\u{301}.css", "content": "b"}, {"path": "caf\u{e9}.css", "content": "c"}]}));
    assert_eq!(e.code, "LAWH.PATH.DUPLICATE");
    let bytes = b"abc";
    let e = h.err("alice", "lawh.publish_start", json!({"page": "p", "title": "t", "files": [{"path": "index.html", "size": 26 * 1024 * 1024, "sha256": sha_hex(bytes)}]}));
    assert_eq!(e.code, "LAWH.BOUNDS.FILE_SIZE");
}

#[test]
fn secret_scanner_returns_sanitized_422_and_cleans_staging() {
    let h = H::new();
    let ws = h.personal("alice");
    let body = format!("<p>config</p><pre>{}</pre>", synthetic_secret());
    let start = h.call(
        "alice",
        "lawh.publish_start",
        json!({"workspace": ws, "page": "leak", "title": "Leak",
        "files": [{"path": "index.html", "size": body.len(), "sha256": sha_hex(body.as_bytes())}]}),
    );
    let upload = start["uploadId"].as_str().unwrap().to_owned();
    let e = h.err(
        "alice",
        "lawh.publish_upload",
        json!({"workspace": ws, "upload_id": upload, "path": "index.html", "content": body}),
    );
    assert_eq!(
        (e.kind, e.code),
        (ErrorKind::Unprocessable, "LAWH.CONTENT.SECRET_DETECTED")
    );
    assert_eq!(e.status(), 422);
    let rendered = format!("{} {:?}", e.message, e.data);
    assert!(
        !rendered.contains(&synthetic_secret()[3..]),
        "error echoed secret material"
    );
    assert_eq!(e.data.unwrap()["ruleClass"], "anthropic-api-key");
    // Staging is gone and the upload can no longer commit.
    let staging = h
        .dir
        .path()
        .join("lawh/objects/tenants")
        .join(&ws)
        .join("staging")
        .join(&upload);
    assert!(!staging.exists());
    assert_eq!(
        h.err(
            "alice",
            "lawh.publish_commit",
            json!({"workspace": ws, "upload_id": upload})
        )
        .kind,
        ErrorKind::Conflict
    );
    assert_eq!(
        h.call("alice", "lawh.pages", json!({"workspace": ws}))["total"],
        0
    );
    let ev = h
        .events
        .lock()
        .unwrap()
        .iter()
        .find(|e| e.event_type == "READING_ROOM.UPLOAD.REJECTED")
        .cloned()
        .unwrap();
    assert!(!ev.payload.to_string().contains(&synthetic_secret()[3..]));
    // The one-shot path rejects too, and nothing is published.
    let e = h.err("alice", "lawh.publish", json!({"workspace": ws, "page": "leak", "title": "x", "files": [{"path": "index.html", "content": body}]}));
    assert_eq!(e.status(), 422);
}

fn object_files(root: &std::path::Path, tenant: &str) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let base = root.join("lawh/objects/tenants").join(tenant).join("blobs");
    if let Ok(shas) = std::fs::read_dir(base) {
        for sha in shas.flatten() {
            for obj in std::fs::read_dir(sha.path()).unwrap().flatten() {
                out.push(obj.path());
            }
        }
    }
    out.sort();
    out
}

#[test]
fn independent_blob_ownership() {
    let h = H::new();
    let a = h.personal("alice");
    let c = h.personal("carol");
    let html = page("same", &[("s1", "identical bytes in two tenants")]);
    h.publish("alice", &a, "default", "same", &html, json!([]));
    h.publish("carol", &c, "default", "same", &html, json!([]));
    let fa = object_files(h.dir.path(), &a);
    let fc = object_files(h.dir.path(), &c);
    assert_eq!((fa.len(), fc.len()), (1, 1));
    // Same sha directory name, different object ids and different ciphertext.
    assert_eq!(
        fa[0].parent().unwrap().file_name(),
        fc[0].parent().unwrap().file_name()
    );
    assert_ne!(fa[0].file_name(), fc[0].file_name());
    let (ca, cc) = (
        std::fs::read(&fa[0]).unwrap(),
        std::fs::read(&fc[0]).unwrap(),
    );
    assert_ne!(ca, cc);
    // A hash alone grants no reuse across tenants or projects.
    let decl =
        json!([{"path": "index.html", "size": html.len(), "sha256": sha_hex(html.as_bytes())}]);
    let d = h.personal("dave");
    let s = h.call(
        "dave",
        "lawh.publish_start",
        json!({"workspace": d, "page": "again", "title": "t", "files": decl}),
    );
    assert_eq!(
        s["reused"],
        json!([]),
        "a hash proven in another tenant grants no reuse"
    );
    let s = h.call(
        "alice",
        "lawh.publish_start",
        json!({"workspace": a, "page": "again", "title": "t", "files": decl}),
    );
    assert_eq!(s["reused"], json!(["index.html"]));
    h.project("alice", &a, "other", json!({}));
    let s = h.call(
        "alice",
        "lawh.publish_start",
        json!({"workspace": a, "project": "other", "page": "again", "title": "t", "files": decl}),
    );
    assert_eq!(s["needed"], json!(["index.html"]));
    // Swapped ciphertext fails authentication instead of serving the other tenant's object.
    std::fs::write(&fa[0], &cc).unwrap();
    assert_eq!(
        h.err(
            "alice",
            "lawh.read",
            json!({"workspace": a, "page": "same"})
        )
        .kind,
        ErrorKind::Internal
    );
    std::fs::write(&fa[0], &ca).unwrap();
    assert!(h.call(
        "alice",
        "lawh.read",
        json!({"workspace": a, "page": "same"})
    )["content"]
        .as_str()
        .unwrap()
        .contains("identical bytes"));
}

#[test]
fn publish_gc_restore_races() {
    let mut h = H::new();
    let ws = h.personal("alice");
    let other = h.personal("carol");
    h.publish(
        "carol",
        &other,
        "default",
        "keep",
        &page("keep", &[]),
        json!([]),
    );
    // Crash between upload and catalog insert: nothing is published, retry succeeds.
    h.faults.arm("publish.commit.before_catalog", 1);
    let e = h.err("alice", "lawh.publish", json!({"workspace": ws, "page": "doc", "title": "Doc", "files": [{"path": "index.html", "content": page("v1", &[])}, {"path": "a.css", "content": "body{}"}]}));
    assert_eq!(e.code, "LAWH.FAULT.INJECTED");
    assert_eq!(
        h.call("alice", "lawh.pages", json!({"workspace": ws}))["total"],
        0
    );
    h.publish("alice", &ws, "default", "doc", &page("v1", &[]), json!([]));
    // An abandoned staging upload is reaped after restart.
    let body = page("abandoned", &[]);
    let s = h.call("alice", "lawh.publish_start", json!({"workspace": ws, "page": "gone", "title": "t", "files": [{"path": "index.html", "size": body.len(), "sha256": sha_hex(body.as_bytes())}]}));
    let upload = s["uploadId"].as_str().unwrap().to_owned();
    h.call(
        "alice",
        "lawh.publish_upload",
        json!({"workspace": ws, "upload_id": upload, "path": "index.html", "content": body}),
    );
    h.restart();
    h.advance(31 * 60 * 1000);
    let report = h.lawh.recover().unwrap();
    // The abandoned upload plus the one left staging by the injected commit crash.
    assert_eq!(report["reapedUploads"], 2);
    assert!(!h
        .dir
        .path()
        .join("lawh/objects/tenants")
        .join(&ws)
        .join("staging")
        .join(&upload)
        .exists());
    // Pins: an in-flight upload reusing a proven blob keeps it alive through GC.
    let v1 = page("v1", &[]);
    let pin = h.call("alice", "lawh.publish_start", json!({"workspace": ws, "page": "doc", "title": "Doc", "files": [{"path": "index.html", "size": v1.len(), "sha256": sha_hex(v1.as_bytes())}]}));
    assert_eq!(pin["reused"], json!(["index.html"]));
    // Orphan object on disk (failed commit residue) is reconciled; referenced ones stay.
    let orphan_dir = h
        .dir
        .path()
        .join("lawh/objects/tenants")
        .join(&ws)
        .join("blobs")
        .join("b".repeat(64));
    std::fs::create_dir_all(&orphan_dir).unwrap();
    std::fs::write(orphan_dir.join(tamma_lawh::ids::ulid(1)), b"junk").unwrap();
    let before_other = object_files(h.dir.path(), &other);
    let gc = h.call("alice", "lawh.gc", json!({"workspace": ws}));
    assert_eq!(gc["deletedObjects"], 1);
    h.call(
        "alice",
        "lawh.publish_commit",
        json!({"workspace": ws, "upload_id": pin["uploadId"]}),
    );
    assert!(h.call(
        "alice",
        "lawh.read",
        json!({"workspace": ws, "page": "doc"})
    )["content"]
        .as_str()
        .unwrap()
        .contains("v1"));
    // Tenant B was untouched by tenant A's GC.
    assert_eq!(object_files(h.dir.path(), &other), before_other);
    h.call(
        "carol",
        "lawh.read",
        json!({"workspace": other, "page": "keep"}),
    );
    // Only admins may run GC.
    let team = h.team("alice", "t");
    h.member("alice", &team, "bob", "manager");
    assert_eq!(
        h.err("bob", "lawh.gc", json!({"workspace": team})).kind,
        ErrorKind::Forbidden
    );
}

#[test]
fn scoped_routes_and_arabic_search() {
    let h = H::new();
    let a = h.team("alice", "acme");
    h.member("alice", &a, "bob", "viewer");
    h.project("alice", &a, "open", json!({}));
    h.project("alice", &a, "secret", json!({"visibility": "restricted"}));
    // Enough hidden hits to saturate a result page.
    for i in 0..25 {
        h.publish(
            "alice",
            &a,
            "secret",
            &format!("hidden-{i}"),
            &page("Hidden", &[("s", "مَدْرَسَة ٢٠٢٦ launch")]),
            json!([]),
        );
    }
    h.publish(
        "alice",
        &a,
        "open",
        "visible",
        &page("Visible", &[("s", "مدرسه 2026 launch")]),
        json!([]),
    );
    h.publish(
        "alice",
        &a,
        "open",
        "scripted",
        &page(
            "Scripted",
            &[(
                "s",
                "<script>hiddenscriptword()</script><style>.stylesword{}</style>",
            )],
        ),
        json!([]),
    );
    for q in ["مدرسة", "مَدرسه", "2026", "٢٠٢٦", "launch", "LAUNCH"] {
        let r = h.call(
            "bob",
            "lawh.search",
            json!({"workspace": a, "q": q, "limit": 5}),
        );
        assert_eq!(r["total"], 1, "{q}: {r}");
        assert_eq!(r["results"][0]["slug"], "visible");
    }
    let r = h.call(
        "alice",
        "lawh.search",
        json!({"workspace": a, "q": "مدرسة", "limit": 5}),
    );
    assert_eq!(
        (r["total"].as_u64(), r["results"].as_array().unwrap().len()),
        (Some(26), 5)
    );
    for hidden in ["hiddenscriptword", "stylesword"] {
        assert_eq!(
            h.call("alice", "lawh.search", json!({"workspace": a, "q": hidden}))["total"],
            0
        );
    }
    assert_eq!(
        h.call("bob", "lawh.pages", json!({"workspace": a}))["total"],
        2
    );
    // Another tenant with identical terms sees only its own.
    let c = h.team("carol", "acme");
    h.publish(
        "carol",
        &c,
        "default",
        "visible",
        &page("Visible", &[("s", "مدرسه launch")]),
        json!([]),
    );
    assert_eq!(
        h.call(
            "carol",
            "lawh.search",
            json!({"workspace": c, "q": "launch"})
        )["total"],
        1
    );
    // Restricted project routes are indistinguishable from unknown ones.
    let hidden = h.err(
        "bob",
        "lawh.read",
        json!({"workspace": a, "project": "secret", "page": "hidden-1"}),
    );
    let unknown = h.err(
        "bob",
        "lawh.read",
        json!({"workspace": a, "project": "nope", "page": "nope"}),
    );
    assert_eq!(
        (hidden.kind, hidden.code, &hidden.message, &hidden.data),
        (unknown.kind, unknown.code, &unknown.message, &unknown.data)
    );
    let _: Value = h.call(
        "bob",
        "lawh.read",
        json!({"workspace": a, "project": "open", "page": "visible"}),
    );
}

#[test]
fn invalid_file_uploads_leave_the_declared_file_available_to_stage() {
    let h = H::new();
    let body = page("fixture", &[]);
    let start=h.call("alice","lawh.publish_start",json!({"page":"staged","title":"Fixture","files":[{"path":"index.html","size":body.len(),"sha256":sha_hex(body.as_bytes())}]}));
    let id = &start["uploadId"];
    for (mut params, message) in [
        (json!({"content":"a"}), "upload needs path"),
        (
            json!({"path":"index.html","content_base64":"!!"}),
            "not valid base64",
        ),
        (
            json!({"path":"undeclared.html","content":"a"}),
            "not declared",
        ),
        (
            json!({"path":"index.html","content":"a","content_base64":"YQ=="}),
            "exactly one",
        ),
    ] {
        params["upload_id"] = id.clone();
        let err = h.err("alice", "lawh.publish_upload", params);
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(err.message.contains(message), "{err}");
    }
    h.call(
        "alice",
        "lawh.publish_upload",
        json!({"upload_id":id,"path":"index.html","content":body}),
    );
    let committed = h.call("alice", "lawh.publish_commit", json!({"upload_id":id}));
    assert_eq!(committed["version"], 1);
}

#[test]
fn incomplete_upload_and_catalog_filters_are_observed_after_publish() {
    let h = H::new();
    let ws = h.personal("alice");
    let html = page("test", &[]);
    let sha = sha_hex(html.as_bytes());
    let request = json!({"workspace":ws,"project":"default","page":"sample","title":"sample","tags":["fixture"],"files":[{"path":"index.html","size":html.len(),"sha256":sha}]});
    let id = h.call("alice", "lawh.publish_start", request)["uploadId"].clone();
    let err = h.err(
        "alice",
        "lawh.publish_commit",
        json!({"workspace":ws,"upload_id":id}),
    );
    assert_eq!(err.code, "LAWH.UPLOAD.INCOMPLETE");
    assert_eq!(err.data.unwrap()["firstPending"], "index.html");
    h.call(
        "alice",
        "lawh.publish_upload",
        json!({"workspace":ws,"upload_id":id,"path":"index.html","content":html}),
    );
    let db = rusqlite::Connection::open(h.lawh.config().dir.join("lawh.sqlite")).unwrap();
    let saved: String = db
        .query_row(
            "SELECT object_id FROM upload_files WHERE upload_id=?1",
            [id.as_str().unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    db.execute(
        "UPDATE upload_files SET object_id=NULL WHERE upload_id=?1",
        [id.as_str().unwrap()],
    )
    .unwrap();
    assert_eq!(
        h.err(
            "alice",
            "lawh.publish_commit",
            json!({"workspace":ws,"upload_id":id})
        )
        .message,
        "staged file without object"
    );
    db.execute(
        "UPDATE upload_files SET object_id=?1 WHERE upload_id=?2",
        [saved.as_str(), id.as_str().unwrap()],
    )
    .unwrap();
    let out = h.call(
        "alice",
        "lawh.publish_commit",
        json!({"workspace":ws,"upload_id":id}),
    );
    let list = |tag: &str| {
        h.call(
            "alice",
            "lawh.search",
            json!({"workspace":ws,"project":"default","tag":tag,"q":"sample"}),
        )
    };
    assert_eq!(list("fixture")["results"][0]["pageId"], out["pageId"]);
    assert_eq!(list("absent")["results"], json!([]));
    for token in ["v1.x.1.1.a", "v1.1.x.1.a", "v1.1.1.x.a"] {
        let err = h
            .lawh
            .read_content(
                &ws,
                out["projectId"].as_str().unwrap(),
                out["pageId"].as_str().unwrap(),
                1,
                "index.html",
                token,
            )
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
    }
}

#[test]
fn grants_from_a_group_and_an_account_compose_with_membership() {
    let h = H::new();
    let ws = h.team("alice", "grants");
    h.member("alice", &ws, "bob", "viewer");
    let project = h.project("alice", &ws, "shared", json!({}));
    let db = rusqlite::Connection::open(h.lawh.config().dir.join("lawh.sqlite")).unwrap();
    db.execute("INSERT INTO groups VALUES(?1,'editors','Editors')", [&ws])
        .unwrap();
    db.execute(
        "INSERT INTO group_members VALUES(?1,'editors','bob')",
        [&ws],
    )
    .unwrap();
    db.execute(
        "INSERT INTO project_grants VALUES(?1,?2,'group','editors','manager')",
        [&ws, &project],
    )
    .unwrap();
    h.call(
        "alice",
        "lawh.project_grant",
        json!({"workspace":ws,"project":project,"account":"bob","level":"commenter"}),
    );
    let body = page("group publish", &[]);
    let published = h.publish("bob", &ws, "shared", "joined", &body, json!([]));
    assert_eq!(published["version"], 1);
    assert_eq!(
        h.err(
            "alice",
            "lawh.project_create",
            json!({"workspace":ws,"slug":"shared"})
        )
        .kind,
        ErrorKind::Conflict
    );
    assert_eq!(
        h.err("alice", "lawh.project_create", json!({"workspace":ws}))
            .kind,
        ErrorKind::Invalid
    );
    let invalid = h.err(
        "alice",
        "lawh.read",
        json!({"workspace":ws,"project":"shared","page":"joined","path":""}),
    );
    assert_eq!(invalid.kind, ErrorKind::NotFound);
    assert_eq!(
        h.err("alice", "unknown", json!({})).kind,
        ErrorKind::Invalid
    );
}

#[test]
fn reading_an_older_blob_after_epoch_rotation_and_collecting_it_after_unlink() {
    let h = H::new();
    let ws = h.personal("alice");
    let body = page("old", &[]);
    h.publish("alice", &ws, "default", "old", &body, json!([]));
    let db = rusqlite::Connection::open(h.lawh.config().dir.join("lawh.sqlite")).unwrap();
    db.execute(
        "UPDATE tenants SET sign_epoch=sign_epoch+1 WHERE tenant_id=?1",
        [&ws],
    )
    .unwrap();
    let read = h.call("alice", "lawh.read", json!({"workspace":ws,"page":"old"}));
    assert_eq!(read["content"], body);
    db.execute(
        "UPDATE pages SET current_version=99 WHERE tenant_id=?1",
        [&ws],
    )
    .unwrap();
    let threads = h.call(
        "alice",
        "lawh.comments",
        json!({"workspace":ws,"page":"old"}),
    );
    assert_eq!(threads["sections"], json!([]));
    db.execute("DELETE FROM manifests WHERE tenant_id=?1", [&ws])
        .unwrap();
    db.execute("DELETE FROM upload_files WHERE tenant_id=?1", [&ws])
        .unwrap();
    h.lawh.gc(&ws).unwrap();
    let left: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM blobs WHERE tenant_id=?1",
            [&ws],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
}
