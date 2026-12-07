//! `--key-file`: the live key from a file only the current user can read. Offline: the live
//! client talks to a scripted endpoint.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]

use std::{
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};

use serde_json::json;
use tamma_connectors::{http::HttpResponse, testing::Scripted};
use tamma_jev_eval::{
    case::Case,
    context::{Builders, ContextMode},
    jev::LiveJev,
    key::{self, KeySource},
    metrics,
    runner::{self, RunConfig},
};

/// A key value assembled at runtime, so the source holds no key-shaped literal.
fn fixture_key() -> String {
    ["ts", "_keyfile_", "fixture9"].concat()
}

fn key_file(dir: &Path, name: &str, contents: &str, mode: u32) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, contents).expect("write");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    path
}

/// The error for a refused file, checked never to echo the path or the contents.
fn refused(path: &Path, contents: &str) -> String {
    let Err(err) = key::read_key_file(path) else {
        panic!("the file must be refused");
    };
    assert!(err.starts_with("--key-file refused"), "{err}");
    assert!(!err.contains(&path.display().to_string()), "path leaked");
    let contents = contents.trim();
    assert!(
        contents.is_empty() || !err.contains(contents),
        "contents leaked"
    );
    err
}

#[test]
fn a_readable_by_others_file_is_refused() {
    let dir = tempfile::tempdir().expect("dir");
    let contents = format!("{}\n", fixture_key());
    for (n, mode) in [0o644, 0o640, 0o604, 0o660].into_iter().enumerate() {
        let path = key_file(dir.path(), &format!("k{n}"), &contents, mode);
        assert!(refused(&path, &contents).contains("chmod 600"), "mode #{n}");
    }
    // 0600 and the stricter 0400 are accepted.
    for (n, mode) in [0o600, 0o400].into_iter().enumerate() {
        let path = key_file(dir.path(), &format!("ok{n}"), &contents, mode);
        let secret = key::read_key_file(&path).expect("accepted");
        assert!(secret.expose() == fixture_key(), "mode #{n}");
    }
}

#[test]
fn a_symlink_and_other_non_files_are_refused() {
    let dir = tempfile::tempdir().expect("dir");
    let contents = fixture_key();
    let target = key_file(dir.path(), "real", &contents, 0o600);
    let link = dir.path().join("link");
    symlink(&target, &link).expect("symlink");
    assert!(refused(&link, &contents).contains("symlink"));
    // A directory, a missing file, and files that are not one key on one line.
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).expect("mkdir");
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    refused(&sub, &contents);
    refused(&dir.path().join("missing"), &contents);
    for (n, bad) in ["", "\n", " \n", &format!("{contents}\nsecond line\n")]
        .into_iter()
        .enumerate()
    {
        let path = key_file(dir.path(), &format!("bad{n}"), bad, 0o600);
        refused(&path, bad);
    }
}

#[test]
fn the_key_file_wins_and_a_bad_one_never_falls_back() {
    let dir = tempfile::tempdir().expect("dir");
    let file_key = fixture_key();
    let env_key = ["ts", "_env_", "fixture9"].concat();
    // One trailing newline (LF or CRLF) is trimmed.
    for (n, contents) in [
        format!("{file_key}\n"),
        format!("{file_key}\r\n"),
        file_key.clone(),
    ]
    .into_iter()
    .enumerate()
    {
        let path = key_file(dir.path(), &format!("k{n}"), &contents, 0o600);
        let (secret, source) = key::resolve(Some(&path), Some(env_key.clone()), || {
            panic!("keychain not consulted")
        })
        .expect("file key");
        assert!(secret.expose() == file_key, "row #{n}");
        assert_eq!(source, KeySource::File);
    }
    // A refused file fails closed: no fallback to the environment or the keychain.
    let open = key_file(dir.path(), "open", &file_key, 0o644);
    assert!(key::resolve(Some(&open), Some(env_key), || panic!(
        "keychain not consulted"
    ))
    .is_err());
}

fn p4_case() -> Case {
    serde_json::from_value(json!({
        "id": "p4-key-file", "point": "P4", "source": "test",
        "state": {"kind": "approval", "tool_kind": "shell", "operation": "git_push",
                  "baseline": "run", "autonomy_level": 50},
        "context": {"tool": "Bash", "input": {"command": "git push origin main"}},
        "baseline": "run", "expected": "ask"
    }))
    .expect("case")
}

#[test]
fn a_valid_key_file_drives_a_live_run_and_never_reaches_the_outputs() {
    let dir = tempfile::tempdir().expect("dir");
    let key_value = fixture_key();
    let path = key_file(dir.path(), "jev.key", &format!("{key_value}\n"), 0o600);
    let (secret, source) = key::load(Some(&path), None).expect("key");
    assert_eq!(source, KeySource::File);

    let wire = Arc::new(Scripted::new());
    let answer = json!({
        "model": tamma_decide::MODEL,
        "answers": {
            "disposition": {"type": "choice", "choice": "ask", "confidence": 0.7,
                            "probabilities": {"run": 0.1, "ask": 0.8, "refuse": 0.1}},
            "none_fits": {"type": "noul", "noul": 0.1}
        },
        "usage": {"input_tokens": 900, "output_tokens": 5}
    });
    wire.on("POST", "/v1/systemone", HttpResponse::json(200, &answer));
    let live = LiveJev::new(wire.clone(), secret);
    let cases = vec![p4_case()];
    let cfg = RunConfig {
        shuffles: 1,
        modes: vec![ContextMode::Abstract],
        ..RunConfig::default()
    };
    let out = runner::run(&cases, &live, &Builders::default(), &cfg);
    assert_eq!(out.calls, 1);
    assert_eq!(out.records[0].action.as_deref(), Some("ask"));

    // The key goes in the authorization header only.
    let sent = wire.requests();
    let auth = sent[0].header("authorization").unwrap_or_default();
    assert!(auth == format!("Bearer {key_value}"), "bearer header");
    let body = String::from_utf8(sent[0].body.clone().unwrap_or_default()).expect("utf8");
    assert!(!body.contains(&key_value), "key in the request body");

    // Neither the key nor the file's path reaches the report or the records.
    let report = serde_json::to_string(&metrics::report(&cases, &out, 1)).expect("report");
    let records: Vec<String> = out
        .records
        .iter()
        .map(|r| serde_json::to_string(r).expect("record"))
        .collect();
    let path_text = path.display().to_string();
    for (n, text) in std::iter::once(&report).chain(&records).enumerate() {
        assert!(!text.contains(&key_value), "output #{n} holds the key");
        assert!(
            !text.contains(&path_text),
            "output #{n} holds the key file's path"
        );
    }
}

#[test]
fn non_text_and_oversized_keys_have_content_free_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let path = key_file(dir.path(), "key", "fixture", 0o600);
    for (bytes, reason) in [
        (vec![0xff], "it is not UTF-8 text"),
        (vec![b'a'; 4097], "it is too large to be a key"),
    ] {
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(
            key::read_key_file(&path).unwrap_err(),
            format!("--key-file refused: {reason}")
        );
    }
    let error = key::resolve(None, None, || Ok(Some("a\nb".into()))).unwrap_err();
    assert_eq!(error, "the stored key is not a valid credential");
}

#[test]
fn rejected_live_replies_reach_the_report_as_errors_without_actions() {
    use tamma_connectors::vault::Secret;
    let cases = [p4_case()];
    let cfg = RunConfig {
        shuffles: 1,
        modes: vec![ContextMode::Abstract],
        ..RunConfig::default()
    };
    let mut busy = HttpResponse::new(429, vec![]);
    busy.headers
        .push(("retry-after-ms".into(), "600000".into()));
    for (response, error) in [
        (
            HttpResponse::new(200, b"invalid".to_vec()),
            "invalid_response",
        ),
        (
            HttpResponse::json(
                200,
                &json!({"model":"other","answers":{},"usage":{"input_tokens":1,"output_tokens":1}}),
            ),
            "model_mismatch",
        ),
        (HttpResponse::new(401, vec![]), "unauthorized"),
        (HttpResponse::new(422, vec![]), "invalid_request"),
        (HttpResponse::new(503, vec![]), "http_503"),
        (busy, "rate_limited"),
    ] {
        let wire = Arc::new(Scripted::new());
        wire.on("POST", "/v1/systemone", response);
        let client = LiveJev::new(wire, Secret::new(fixture_key()).unwrap());
        let out = runner::run(&cases, &client, &Builders::default(), &cfg);
        assert_eq!(out.records.len(), 1);
        assert_eq!(out.records[0].error.as_deref(), Some(error));
        assert!(out.records[0].action.is_none());
        assert_eq!(metrics::report(&cases, &out, 1).calls, 1);
    }
}

#[test]
fn transport_failure_reaches_the_offline_fallback_count() {
    use tamma_connectors::{testing::FakeProviders, vault::Secret};
    let wire = Arc::new(FakeProviders::new());
    wire.set_offline(true);
    let live = LiveJev::new(wire, Secret::new(fixture_key()).unwrap());
    let cases = [p4_case()];
    let cfg = RunConfig {
        modes: vec![ContextMode::Abstract],
        shuffles: 1,
        ..RunConfig::default()
    };
    let result = runner::run(&cases, &live, &Builders::default(), &cfg);
    assert_eq!(result.records.len(), 1);
    assert_eq!(result.records[0].error.as_deref(), Some("offline"));
    assert!(result.records[0].action.is_none());
}

#[test]
fn an_existing_non_openable_key_file_has_a_content_free_error() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("fixture");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    assert_eq!(
        key::read_key_file(&socket).unwrap_err(),
        "--key-file refused: it cannot be read"
    );
}
