//! The Juice service against the in-memory fake: sign-in, reuse, renewal and every operation.

use std::io::{Read, Write};
use std::net::TcpStream;

use serde_json::json;

use super::*;
use crate::testing::juice::{page, FakeJuice};
use crate::vault::MemoryVault;

/// A well-formed key that exists only in the fake.
const KEY: &str = "ms_live_fake_key_for_tests_0001";

struct Fx {
    fake: Arc<FakeJuice>,
    vault: Arc<MemoryVault>,
    juice: Arc<Juice>,
}

fn fx() -> Fx {
    let fake = Arc::new(FakeJuice::new());
    fake.add_api_key(KEY);
    let vault = Arc::new(MemoryVault::new());
    let juice = Juice::new(fake.clone(), Some(vault.clone()));
    Fx { fake, vault, juice }
}

fn keyed() -> Fx {
    let f = fx();
    f.juice.set_api_key(KEY).unwrap();
    f
}

/// Plays the browser following the redirect back to the app.
fn visit(redirect: &str) -> String {
    let url = reqwest::Url::parse(redirect).unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", url.port().expect("loopback port"))).unwrap();
    let target = format!("{}?{}", url.path(), url.query().unwrap_or_default());
    write!(stream, "GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
    let mut reply = String::new();
    let _ = stream.read_to_string(&mut reply);
    reply
}

fn settle(juice: &Juice) -> JuiceStatus {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status = juice.status();
        if status.sign_in != "waiting" {
            return status;
        }
        assert!(Instant::now() < deadline, "the sign-in never settled");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn signed_in() -> Fx {
    let f = fx();
    let url = f.juice.sign_in_start().unwrap();
    assert_eq!(f.juice.status().sign_in, "waiting");
    let reply = visit(&f.fake.approve(&url));
    assert!(reply.contains("Juice is connected"), "{reply}");
    let status = settle(&f.juice);
    assert_eq!(status.sign_in_error, None);
    assert!(status.connected);
    f
}

fn stored(vault: &MemoryVault) -> Option<Credential> {
    let reference = Juice::reference(vault);
    let secret = vault.resolve(VAULT_ACCOUNT, &reference).ok()?;
    serde_json::from_str(secret.expose()).ok()
}

fn failure(result: Result<Value, JuiceError>) -> JuiceError {
    result.expect_err("the call must fail")
}

#[test]
fn every_operation_is_one_distinct_juice_tool() {
    let mut tools = std::collections::BTreeSet::new();
    for op in JuiceOp::ALL {
        assert!(tools.insert(op.tool()), "{op:?} repeats a tool");
        assert_eq!(JuiceOp::from_tool(op.tool()), Some(op));
        let expected = if op == JuiceOp::WaitForGeneration {
            WAIT_TIMEOUT
        } else {
            CALL_TIMEOUT
        };
        assert_eq!(op.timeout(), expected);
    }
    assert_eq!(JuiceOp::from_tool("drop_everything"), None);
    let writes: Vec<&str> = JuiceOp::ALL
        .into_iter()
        .filter(|op| !op.is_read())
        .map(JuiceOp::tool)
        .collect();
    assert_eq!(
        writes,
        [
            "create_generation",
            "cancel_generation",
            "share_generation",
            "unshare_generation",
            "delete_generation"
        ]
    );
}

#[test]
fn api_keys_have_a_fixed_shape() {
    for (key, ok) in [
        (KEY, true),
        ("ms_live_abcDEF-_12", true),
        ("ms_live_short", false),
        ("ms_test_abcdefgh1234", false),
        ("abcdefgh12345678", false),
        ("ms_live_has space12", false),
        ("ms_live_line\nbreak12", false),
        ("", false),
    ] {
        assert_eq!(valid_api_key(key), ok, "case {ok}");
    }
    assert!(!valid_api_key(&format!("ms_live_{}", "a".repeat(513))));
}

#[test]
fn a_stored_credential_never_prints_itself() {
    let key = Credential::ApiKey { key: KEY.into() };
    let token = Credential::Oauth {
        access_token: "fake-access".into(),
        refresh_token: Some("fake-refresh".into()),
        expires_at: Some(5),
        client_id: "c".into(),
        token_endpoint: "https://auth.tryjuice.ai/token".into(),
    };
    for (credential, method, bearer) in [(key, "api_key", KEY), (token, "oauth", "fake-access")] {
        assert_eq!(credential.method(), method);
        assert_eq!(credential.bearer(), bearer);
        let shown = format!("{credential:?}");
        assert_eq!(shown, format!("Credential({method}, <redacted>)"));
        let json = serde_json::to_string(&credential).unwrap();
        assert_eq!(
            serde_json::from_str::<Credential>(&json).unwrap(),
            credential
        );
    }
    let f = keyed();
    assert_eq!(
        format!("{:?}", f.juice),
        "Juice { vault: Some(\"memory\"), .. }"
    );
}

#[test]
fn an_api_key_is_checked_stored_and_reused() {
    let f = fx();
    let before = f.juice.status();
    assert!(!before.connected && before.store_available);
    assert_eq!((before.method, before.sign_in), (None, "idle"));

    let status = f.juice.set_api_key(&format!("  {KEY}\n")).unwrap();
    assert!(status.connected);
    assert_eq!(status.method, Some("api_key"));
    assert_eq!(
        stored(&f.vault),
        Some(Credential::ApiKey { key: KEY.into() })
    );
    // The key was checked against Juice before it was kept.
    assert_eq!(f.fake.count("get_account"), 1);

    let account = f.juice.call(JuiceOp::GetAccount, &json!({})).unwrap();
    assert_eq!(account["credits"], 100);
    f.juice.call(JuiceOp::ListModels, &json!({})).unwrap();

    // A new daemon finds the same sign-in in the store.
    let again = Juice::new(f.fake.clone(), Some(f.vault.clone()));
    assert!(again.status().connected);
    assert_eq!(
        again.call(JuiceOp::GetAccount, &json!({})).unwrap()["credits"],
        100
    );

    // The key only ever travels in the Authorization header of a call to Juice's MCP server.
    for request in f.fake.requests() {
        assert_eq!(request.url, MCP_URL);
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {KEY}").as_str())
        );
        assert!(
            !String::from_utf8_lossy(request.body.as_deref().unwrap_or_default()).contains(KEY)
        );
        assert!(!format!("{request:?}").contains(KEY));
    }
    // One instance opens its MCP session once.
    let opened = f
        .fake
        .requests()
        .iter()
        .filter(|r| r.json_body()["method"] == "initialize")
        .count();
    assert_eq!(
        opened, 3,
        "the key check, the first instance, the second instance"
    );
}

#[test]
fn a_key_that_cannot_be_kept_is_a_typed_error() {
    let f = fx();
    assert_eq!(
        f.juice.set_api_key("not a key"),
        Err(SignInError::InvalidKey)
    );
    assert!(
        f.fake.requests().is_empty(),
        "a malformed key is never sent"
    );
    assert_eq!(
        f.juice.set_api_key("ms_live_unknown_key_0002"),
        Err(SignInError::KeyRefused)
    );
    f.fake.set_access_disabled(true);
    assert_eq!(f.juice.set_api_key(KEY), Err(SignInError::KeyRefused));
    f.fake.set_access_disabled(false).set_offline(true);
    assert_eq!(f.juice.set_api_key(KEY), Err(SignInError::Unreachable));
    f.fake.set_offline(false);
    f.vault.set_locked(true);
    assert_eq!(f.juice.set_api_key(KEY), Err(SignInError::Store));
    let status = f.juice.status();
    assert!(!status.connected && !status.store_available);
    f.vault.set_locked(false);
    assert!(stored(&f.vault).is_none());

    let no_store = Juice::new(f.fake.clone(), None);
    assert_eq!(no_store.set_api_key(KEY), Err(SignInError::Store));
    assert_eq!(no_store.sign_in_start(), Err(SignInError::Store));
    assert_eq!(no_store.sign_out(), Err(SignInError::Store));
    assert!(!no_store.status().store_available);
    assert_eq!(
        failure(no_store.call(JuiceOp::GetAccount, &json!({}))).detail["reason"],
        "credential_store_unavailable"
    );
    assert_eq!(format!("{no_store:?}"), "Juice { vault: None, .. }");
}

#[test]
fn a_key_juice_answers_for_is_kept_even_when_the_answer_is_an_error() {
    // The check call reaching Juice and getting a non-auth answer proves the key.
    #[derive(Debug)]
    struct Busy(FakeJuice);
    impl HttpTransport for Busy {
        fn send(
            &self,
            req: &HttpRequest,
        ) -> Result<crate::http::HttpResponse, crate::http::TransportError> {
            if req.json_body()["method"] == "tools/call" {
                return Ok(crate::http::HttpResponse::json(
                    429,
                    &json!({"error": {"code": "TOO_MANY_REQUESTS"}}),
                ));
            }
            self.0.send(req)
        }
    }
    let fake = FakeJuice::new();
    fake.add_api_key(KEY);
    let vault = Arc::new(MemoryVault::new());
    let juice = Juice::new(Arc::new(Busy(fake)), Some(vault.clone()));
    assert!(juice.set_api_key(KEY).unwrap().connected);
    assert!(stored(&vault).is_some());
}

#[test]
fn a_key_juice_did_not_confirm_is_not_saved() {
    // The key check got no answer that proves the key: a timeout, a lost reply, or a reply
    // that says nothing about the account.
    #[derive(Debug)]
    struct Answers(FakeJuice, Result<crate::http::HttpResponse, &'static str>);
    impl HttpTransport for Answers {
        fn send(
            &self,
            req: &HttpRequest,
        ) -> Result<crate::http::HttpResponse, crate::http::TransportError> {
            if req.json_body()["method"] == "tools/call" {
                return self
                    .1
                    .clone()
                    .map_err(|e| crate::http::TransportError::LostAfterSend(e.into()));
            }
            self.0.send(req)
        }
    }
    let json = |status: u16, code: &str| {
        Ok(crate::http::HttpResponse::json(
            status,
            &json!({"error": {"code": code}}),
        ))
    };
    for (name, answer) in [
        ("timeout", json(504, "TIMEOUT")),
        ("lost reply", Err("timed out waiting for the reply")),
        ("not found", json(404, "NOT_FOUND")),
        ("bad request", json(400, "INVALID_REQUEST")),
    ] {
        let fake = FakeJuice::new();
        fake.add_api_key(KEY);
        let vault = Arc::new(MemoryVault::new());
        let juice = Juice::new(Arc::new(Answers(fake, answer)), Some(vault.clone()));
        assert_eq!(
            juice.set_api_key(KEY),
            Err(SignInError::KeyUnchecked),
            "{name}"
        );
        assert!(stored(&vault).is_none(), "{name}: nothing was saved");
        assert!(!juice.status().connected, "{name}");
    }
    assert!(SignInError::KeyUnchecked
        .message()
        .to_lowercase()
        .contains("try again"));
}

#[test]
fn signing_out_forgets_the_credential() {
    let f = keyed();
    let status = f.juice.sign_out().unwrap();
    assert!(!status.connected);
    assert!(stored(&f.vault).is_none());
    assert!(f.vault.generations(VAULT_ACCOUNT).is_empty());
    let error = failure(f.juice.call(JuiceOp::GetAccount, &json!({})));
    assert_eq!(error.failure, JuiceFailure::NotSignedIn);
    assert_eq!(error.detail["reason"], "no_credential");
    // Signing out twice is fine.
    assert!(!f.juice.sign_out().unwrap().connected);
    f.vault.set_locked(true);
    assert_eq!(f.juice.sign_out(), Err(SignInError::Store));
}

#[test]
fn a_stored_value_this_version_cannot_read_is_no_sign_in() {
    let f = fx();
    f.vault
        .stage(
            VAULT_ACCOUNT,
            VAULT_GENERATION,
            &Secret::new("{\"kind\":\"later\"}").unwrap(),
        )
        .unwrap();
    let status = f.juice.status();
    assert!(!status.connected && status.store_available);
    assert_eq!(
        failure(f.juice.call(JuiceOp::GetAccount, &json!({}))).failure,
        JuiceFailure::NotSignedIn
    );
}

#[test]
fn the_browser_sign_in_is_stored_and_reused() {
    let f = signed_in();
    assert_eq!(f.juice.status().method, Some("oauth"));
    let Some(Credential::Oauth {
        access_token,
        refresh_token,
        expires_at,
        client_id,
        token_endpoint,
    }) = stored(&f.vault)
    else {
        panic!("an OAuth credential must be stored");
    };
    assert!(refresh_token.is_some());
    assert!(expires_at.is_some_and(|at| at > now_epoch_secs()));
    assert_eq!(token_endpoint, "https://auth.tryjuice.ai/token");
    assert!(!client_id.is_empty());

    assert_eq!(
        f.juice.call(JuiceOp::GetAccount, &json!({})).unwrap()["credits"],
        100
    );
    let again = Juice::new(f.fake.clone(), Some(f.vault.clone()));
    assert_eq!(
        again.call(JuiceOp::GetAccount, &json!({})).unwrap()["credits"],
        100
    );

    // Tokens travel only as a bearer header to the MCP server, or in the token request body.
    for request in f.fake.requests() {
        let text = format!("{request:?}");
        assert!(
            !text.contains(&access_token),
            "a token reached a debug print"
        );
        if request.url != MCP_URL {
            assert_eq!(request.header("authorization"), None, "{}", request.url);
        }
    }
}

#[test]
fn an_access_token_is_renewed_before_and_after_it_expires() {
    let f = signed_in();
    let token_requests = |f: &Fx| {
        f.fake
            .requests()
            .iter()
            .filter(|r| r.url.ends_with("/token"))
            .count()
    };
    assert_eq!(token_requests(&f), 1);

    // Juice stops accepting the token early: one renewal, then the call succeeds.
    let before = stored(&f.vault).unwrap();
    f.fake.expire_access_tokens();
    assert_eq!(
        f.juice.call(JuiceOp::GetAccount, &json!({})).unwrap()["credits"],
        100
    );
    assert_eq!(token_requests(&f), 2);
    let after = stored(&f.vault).unwrap();
    assert_ne!(before.bearer(), after.bearer());

    // A token about to expire is renewed before it is used.
    f.fake.set_expires_in(Some(30));
    f.fake.expire_access_tokens();
    f.juice.call(JuiceOp::GetAccount, &json!({})).unwrap();
    assert_eq!(token_requests(&f), 3);
    f.juice.call(JuiceOp::GetAccount, &json!({})).unwrap();
    assert_eq!(
        token_requests(&f),
        4,
        "a 30 second token is renewed on every call"
    );

    // A server that keeps its refresh token: the old one is kept in the store.
    f.fake.set_rotate_refresh(false);
    let Some(Credential::Oauth {
        refresh_token: kept,
        ..
    }) = stored(&f.vault)
    else {
        panic!("oauth");
    };
    f.juice.call(JuiceOp::GetAccount, &json!({})).unwrap();
    let Some(Credential::Oauth { refresh_token, .. }) = stored(&f.vault) else {
        panic!("oauth");
    };
    assert_eq!(refresh_token, kept);

    // A token with no stated lifetime is used until Juice refuses it.
    f.fake.set_expires_in(None);
    f.juice.call(JuiceOp::GetAccount, &json!({})).unwrap();
    let at = token_requests(&f);
    f.juice.call(JuiceOp::GetAccount, &json!({})).unwrap();
    assert_eq!(token_requests(&f), at);

    // Renewal cannot reach Juice: unavailable, and the sign-in is kept.
    f.fake.expire_access_tokens();
    #[derive(Debug)]
    struct NoTokenService(Arc<FakeJuice>);
    impl HttpTransport for NoTokenService {
        fn send(
            &self,
            req: &HttpRequest,
        ) -> Result<crate::http::HttpResponse, crate::http::TransportError> {
            if req.url.ends_with("/token") {
                return Err(crate::http::TransportError::Offline("down".into()));
            }
            self.0.send(req)
        }
    }
    let cut = Juice::new(
        Arc::new(NoTokenService(f.fake.clone())),
        Some(f.vault.clone()),
    );
    assert_eq!(
        failure(cut.call(JuiceOp::GetAccount, &json!({}))).failure,
        JuiceFailure::Unavailable
    );
    assert!(cut.status().connected);

    // The store locks between reading the token and saving the renewed one.
    #[derive(Debug)]
    struct LockOnRenew(Arc<FakeJuice>, Arc<MemoryVault>);
    impl HttpTransport for LockOnRenew {
        fn send(
            &self,
            req: &HttpRequest,
        ) -> Result<crate::http::HttpResponse, crate::http::TransportError> {
            let reply = self.0.send(req);
            if req.url.ends_with("/token") {
                self.1.set_locked(true);
            }
            reply
        }
    }
    let locking = Juice::new(
        Arc::new(LockOnRenew(f.fake.clone(), f.vault.clone())),
        Some(f.vault.clone()),
    );
    let error = failure(locking.call(JuiceOp::GetAccount, &json!({})));
    assert_eq!(error.failure, JuiceFailure::NotSignedIn);
    assert_eq!(error.detail["reason"], "credential_store_unavailable");
    f.vault.set_locked(false);
}

#[test]
fn a_revoked_sign_in_is_not_signed_in() {
    let f = signed_in();
    f.fake.revoke_sign_in();
    let error = failure(f.juice.call(JuiceOp::GetAccount, &json!({})));
    assert_eq!(error.failure, JuiceFailure::NotSignedIn);
    assert_eq!(error.detail["reason"], "sign_in_expired");
    assert!(error.failure.needs_person());

    // An API key Juice stops accepting has nothing to renew with.
    let k = keyed();
    let unknown = Juice::new(Arc::new(FakeJuice::new()), Some(k.vault.clone()));
    assert_eq!(
        failure(unknown.call(JuiceOp::GetAccount, &json!({}))).failure,
        JuiceFailure::NotSignedIn
    );
}

#[test]
fn two_calls_that_find_the_token_stale_renew_it_once() {
    let f = signed_in();
    f.fake.set_expires_in(Some(3600));
    // Makes the stored token look expired without Juice having dropped it.
    let age = |f: &Fx| {
        let Some(Credential::Oauth {
            access_token,
            refresh_token,
            client_id,
            token_endpoint,
            ..
        }) = stored(&f.vault)
        else {
            panic!("oauth");
        };
        let aged = Credential::Oauth {
            access_token,
            refresh_token,
            expires_at: Some(1),
            client_id,
            token_endpoint,
        };
        f.juice.store(&aged).unwrap();
    };
    age(&f);
    let stale = f.juice.load().unwrap().unwrap();

    // One call renews; a second that read the same stale token then finds the new one.
    let first = f.juice.credential(false).unwrap();
    assert_ne!(first.bearer(), stale.bearer());
    let token_requests = f
        .fake
        .requests()
        .iter()
        .filter(|r| r.url.ends_with("/token"))
        .count();
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let juice = f.juice.clone();
            std::thread::spawn(move || juice.credential(false).unwrap().bearer().to_owned())
        })
        .collect();
    for t in threads {
        assert_eq!(t.join().unwrap(), first.bearer());
    }
    let after = f
        .fake
        .requests()
        .iter()
        .filter(|r| r.url.ends_with("/token"))
        .count();
    assert_eq!(after, token_requests);

    // A forced renewal that lost the race reuses the winner's token.
    age(&f);
    let racing: Vec<_> = (0..4)
        .map(|_| {
            let juice = f.juice.clone();
            std::thread::spawn(move || juice.credential(false).unwrap().bearer().to_owned())
        })
        .collect();
    let bearers: std::collections::BTreeSet<String> =
        racing.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(
        bearers.len(),
        1,
        "every call ends with the same renewed token"
    );

    // The sign-in is replaced by an API key while a renewal waits: the key is used.
    age(&f);
    let held = lock(&f.juice.refreshing);
    let juice = f.juice.clone();
    let waiter = std::thread::spawn(move || juice.credential(false).unwrap().method());
    std::thread::sleep(Duration::from_millis(100));
    f.juice
        .store(&Credential::ApiKey { key: KEY.into() })
        .unwrap();
    drop(held);
    assert_eq!(waiter.join().unwrap(), "api_key");
}

#[test]
fn a_browser_sign_in_that_does_not_finish_says_why() {
    // The person says no.
    let f = fx();
    let url = f.juice.sign_in_start().unwrap();
    visit(&f.fake.deny(&url));
    let status = settle(&f.juice);
    assert_eq!(status.sign_in, "failed");
    assert_eq!(status.sign_in_error, Some(SignInError::Denied));
    assert!(!status.connected);

    // The person cancels.
    f.juice.sign_in_start().unwrap();
    let status = f.juice.sign_in_cancel();
    assert_eq!(status.sign_in_error, Some(SignInError::Cancelled));
    // Cancelling when nothing is open changes nothing.
    assert_eq!(
        f.juice.sign_in_cancel().sign_in_error,
        Some(SignInError::Cancelled)
    );

    // Nobody comes back.
    let quick = Juice::with_sign_in_window(
        f.fake.clone(),
        Some(f.vault.clone()),
        Duration::from_millis(50),
    );
    quick.sign_in_start().unwrap();
    assert_eq!(settle(&quick).sign_in_error, Some(SignInError::TimedOut));

    // The code is refused at the token service.
    let url = f.juice.sign_in_start().unwrap();
    let mut back = reqwest::Url::parse(&f.fake.approve(&url)).unwrap();
    let pairs: Vec<(String, String)> = back
        .query_pairs()
        .map(|(k, v)| {
            let v = if k == "code" {
                "forged".to_owned()
            } else {
                v.into_owned()
            };
            (k.into_owned(), v)
        })
        .collect();
    back.query_pairs_mut().clear().extend_pairs(pairs);
    visit(back.as_str());
    assert_eq!(settle(&f.juice).sign_in_error, Some(SignInError::Exchange));

    // The store locks before the tokens can be saved.
    let url = f.juice.sign_in_start().unwrap();
    f.vault.set_locked(true);
    visit(&f.fake.approve(&url));
    assert_eq!(settle(&f.juice).sign_in_error, Some(SignInError::Store));
    f.vault.set_locked(false);
    assert!(stored(&f.vault).is_none());

    // Juice cannot be reached, or offers no way to register this app.
    f.fake.set_offline(true);
    assert_eq!(f.juice.sign_in_start(), Err(SignInError::Unreachable));
    f.fake.set_offline(false).set_registration(false);
    assert_eq!(f.juice.sign_in_start(), Err(SignInError::NotSupported));
}

#[test]
fn a_newer_sign_in_replaces_an_older_one() {
    let f = fx();
    let first = f.juice.sign_in_start().unwrap();
    let second = f.juice.sign_in_start().unwrap();
    assert_ne!(first, second);
    assert_eq!(f.juice.status().sign_in, "waiting");
    visit(&f.fake.approve(&second));
    let status = settle(&f.juice);
    assert!(status.connected);
    assert_eq!(status.sign_in_error, None);

    // An API key set while the browser is open wins, and the open sign-in is dropped.
    let g = fx();
    let url = g.juice.sign_in_start().unwrap();
    g.juice.set_api_key(KEY).unwrap();
    assert_eq!(g.juice.status().sign_in, "idle");
    let redirect = g.fake.approve(&url);
    // The listener is closing; the late redirect must not replace the key.
    let _ = std::panic::catch_unwind(|| visit(&redirect));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(g.juice.status().method, Some("api_key"));

    // A result for a sign-in that was replaced is ignored.
    let h = fx();
    h.juice.finish_sign_in(
        99,
        Err(SignInError::Denied),
        "c",
        "https://auth.tryjuice.ai/token",
    );
    assert_eq!(h.juice.status().sign_in, "idle");
}

#[test]
fn a_design_is_created_waited_for_and_downloaded() {
    let f = keyed();
    f.fake.set_checks_to_finish(2);
    let made = f
        .juice
        .call(
            JuiceOp::CreateGeneration,
            &json!({"prompt": "A pricing page"}),
        )
        .unwrap();
    let id = made["id"].as_str().unwrap().to_owned();
    assert_eq!(made["status"], "pending");
    assert_eq!(f.fake.credits(), 99);

    // The first wait runs out; the second sees the job finish.
    let waiting = failure(f.juice.call(JuiceOp::WaitForGeneration, &json!({"id": id})));
    assert_eq!(waiting.failure, JuiceFailure::Timeout);
    assert_eq!(waiting.detail["generation_id"], id.as_str());
    let done = f
        .juice
        .call(JuiceOp::WaitForGeneration, &json!({"id": id}))
        .unwrap();
    assert_eq!(done["status"], "completed");

    let link = f
        .juice
        .call(JuiceOp::GetGenerationDownloadUrl, &json!({"id": id}))
        .unwrap();
    let html = f
        .juice
        .fetch_design(link["html_url"].as_str().unwrap())
        .unwrap();
    assert_eq!(html, page("A pricing page"));
    assert!(
        !f.fake.link_carried_credentials(),
        "the link is the whole permission"
    );

    let inline = f
        .juice
        .call(JuiceOp::GetGenerationHtml, &json!({"id": id}))
        .unwrap();
    assert_eq!(inline["text"], page("A pricing page"));
    let full = f
        .juice
        .call(
            JuiceOp::GetGeneration,
            &json!({"id": id, "include_artifacts": true}),
        )
        .unwrap();
    assert_eq!(full["artifacts"]["html"], page("A pricing page"));
    let list = f.juice.call(JuiceOp::ListGenerations, &json!({})).unwrap();
    assert_eq!(list["data"][0]["id"], id.as_str());

    let share = f
        .juice
        .call(JuiceOp::ShareGeneration, &json!({"id": id}))
        .unwrap();
    assert!(share["url"]
        .as_str()
        .unwrap()
        .starts_with("https://designs.tryjuice.ai/"));
    let same = f
        .juice
        .call(JuiceOp::GetGenerationShare, &json!({"id": id}))
        .unwrap();
    assert_eq!(same["slug"], share["slug"]);
    let off = f
        .juice
        .call(JuiceOp::UnshareGeneration, &json!({"id": id}))
        .unwrap();
    assert!(off["revoked_at"].is_string());
    let gone = f
        .juice
        .call(JuiceOp::DeleteGeneration, &json!({"id": id}))
        .unwrap();
    assert_eq!(gone["status"], "deleted");
    assert_eq!(f.fake.status(&id).as_deref(), Some("deleted"));

    // Every operation reached Juice under its own tool name.
    let called: std::collections::BTreeSet<String> =
        f.fake.calls().into_iter().map(|(tool, _)| tool).collect();
    for op in JuiceOp::ALL {
        if !matches!(op, JuiceOp::ListModels | JuiceOp::CancelGeneration) {
            assert!(called.contains(op.tool()), "{op:?} was not called");
        }
    }
}

#[test]
fn several_designs_and_event_stream_replies_work_the_same() {
    let f = keyed();
    f.fake.set_event_stream(true).set_sessions(true);
    let made = f
        .juice
        .call(
            JuiceOp::CreateGeneration,
            &json!({"prompt": "Three takes", "count": 3}),
        )
        .unwrap();
    let ids: Vec<&str> = made["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 3);
    let done = f
        .juice
        .call(JuiceOp::WaitForGeneration, &json!({"ids": ids}))
        .unwrap();
    assert_eq!(done["timed_out"], false);
    let canceled = {
        let one = f
            .juice
            .call(JuiceOp::CreateGeneration, &json!({"prompt": "Never mind"}))
            .unwrap();
        let id = one["id"].as_str().unwrap().to_owned();
        f.juice
            .call(JuiceOp::CancelGeneration, &json!({"id": id}))
            .unwrap();
        failure(f.juice.call(JuiceOp::WaitForGeneration, &json!({"id": id})))
    };
    assert_eq!(canceled.failure, JuiceFailure::Canceled);
}

/// One way to make the fake end a call in each failure, table-driven from the enum.
fn provoke(failure: JuiceFailure) -> JuiceError {
    let f = keyed();
    let create = |f: &Fx, prompt: &str| {
        f.juice
            .call(JuiceOp::CreateGeneration, &json!({"prompt": prompt}))
    };
    let job_ending_with = |f: &Fx, code: &str| {
        f.fake.fail_jobs_with(Some(code));
        let id = create(f, "A page").unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        f.juice.call(JuiceOp::WaitForGeneration, &json!({"id": id}))
    };
    let result = match failure {
        JuiceFailure::NotSignedIn => {
            f.juice.sign_out().unwrap();
            create(&f, "A page")
        }
        JuiceFailure::OutOfCredits => {
            f.fake.set_credits(0);
            create(&f, "A page")
        }
        JuiceFailure::PromptRefused => create(&f, "A forbidden page"),
        JuiceFailure::TooManyJobs => {
            f.fake.set_max_active(1);
            create(&f, "First").unwrap();
            create(&f, "Second")
        }
        JuiceFailure::Timeout => {
            f.fake.set_checks_to_finish(5);
            let id = create(&f, "Slow").unwrap()["id"]
                .as_str()
                .unwrap()
                .to_owned();
            f.juice.call(JuiceOp::WaitForGeneration, &json!({"id": id}))
        }
        JuiceFailure::AccessDisabled => {
            f.fake.set_access_disabled(true);
            create(&f, "A page")
        }
        JuiceFailure::NotFound => f
            .juice
            .call(JuiceOp::GetGeneration, &json!({"id": "gen_none"})),
        JuiceFailure::NotCompleted => {
            f.fake.set_checks_to_finish(5);
            let id = create(&f, "Slow").unwrap()["id"]
                .as_str()
                .unwrap()
                .to_owned();
            f.juice.call(JuiceOp::GetGenerationHtml, &json!({"id": id}))
        }
        JuiceFailure::InvalidRequest => create(&f, "   "),
        JuiceFailure::GenerationFailed => job_ending_with(&f, "GENERATION_FAILED"),
        JuiceFailure::Canceled => {
            f.fake.set_checks_to_finish(5);
            let id = create(&f, "Slow").unwrap()["id"]
                .as_str()
                .unwrap()
                .to_owned();
            f.juice
                .call(JuiceOp::CancelGeneration, &json!({"id": id}))
                .unwrap();
            f.juice.call(JuiceOp::WaitForGeneration, &json!({"id": id}))
        }
        JuiceFailure::Unavailable => {
            f.fake.set_offline(true);
            create(&f, "A page")
        }
        JuiceFailure::OutcomeUnknown => {
            f.fake.set_lose_replies(true);
            create(&f, "A page")
        }
    };
    result.expect_err("the fake must refuse")
}

#[test]
fn a_create_whose_reply_is_lost_after_sending_is_outcome_unknown_not_retry_later() {
    let f = keyed();
    f.fake.set_lose_replies(true);
    let error = f
        .juice
        .call(JuiceOp::CreateGeneration, &json!({"prompt": "A page"}))
        .unwrap_err();
    assert_eq!(error.failure, JuiceFailure::OutcomeUnknown);
    // Juice did make it and charge for it: retrying blindly would pay twice.
    assert_eq!(f.fake.count("create_generation"), 1);
    assert_eq!(f.fake.credits(), 99);
    assert!(!error.failure.retry_later());
    assert!(error.message().contains("list_generations"));
    // A read whose reply is lost changed nothing, so trying again is safe.
    let read = f
        .juice
        .call(JuiceOp::ListGenerations, &json!({}))
        .unwrap_err();
    assert_eq!(read.failure, JuiceFailure::Unavailable);
    // Once replies come back, the design is there to find.
    f.fake.set_lose_replies(false);
    let listed = f.juice.call(JuiceOp::ListGenerations, &json!({})).unwrap();
    assert!(listed.to_string().contains("gen_"), "{listed}");
}

#[test]
fn every_failure_reaches_the_caller_as_itself() {
    for expected in JuiceFailure::ALL {
        let error = provoke(expected);
        assert_eq!(error.failure, expected, "{:?}", error.detail);
        assert_eq!(error.to_value()["outcome"], expected.as_str());
    }
    // The facts a person needs come with the failure.
    let broke = provoke(JuiceFailure::OutOfCredits);
    assert_eq!(
        broke.detail["billing_url"],
        "https://tryjuice.ai/platform/dashboard/billing"
    );
    assert_eq!(broke.detail["balance_usd"], 0);
    let busy = provoke(JuiceFailure::TooManyJobs);
    assert_eq!(
        (&busy.detail["active_jobs"], &busy.detail["max_active_jobs"]),
        (&json!(1), &json!(1))
    );
    // Nothing was created or charged by a refused create.
    let f = keyed();
    f.fake.set_credits(0);
    let _ = f
        .juice
        .call(JuiceOp::CreateGeneration, &json!({"prompt": "A page"}));
    assert_eq!(f.fake.credits(), 0);
    assert!(
        f.juice.call(JuiceOp::ListGenerations, &json!({})).unwrap()["data"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_job_that_ends_badly_is_named_by_its_error_code() {
    for (code, expected) in [
        ("CONTENT_FILTERED", JuiceFailure::PromptRefused),
        ("TIMEOUT", JuiceFailure::Timeout),
        ("EMPTY_OUTPUT", JuiceFailure::GenerationFailed),
        ("INTERRUPTED", JuiceFailure::GenerationFailed),
        ("INTERNAL_ERROR", JuiceFailure::Unavailable),
    ] {
        let f = keyed();
        f.fake.fail_jobs_with(Some(code));
        let made = f
            .juice
            .call(JuiceOp::CreateGeneration, &json!({"prompt": "A page"}))
            .unwrap();
        let id = made["id"].as_str().unwrap();
        let error = failure(f.juice.call(JuiceOp::WaitForGeneration, &json!({"id": id})));
        assert_eq!(error.failure, expected, "{code}");
        assert_eq!(error.detail["code"], code);
        // Reading the job is still a value: the caller asked what state it is in.
        let read = f
            .juice
            .call(JuiceOp::GetGeneration, &json!({"id": id}))
            .unwrap();
        assert_eq!(read["status"], "failed");
    }
}

#[test]
fn a_download_link_is_fetched_without_a_credential_and_fails_as_itself() {
    let f = keyed();
    let made = f
        .juice
        .call(JuiceOp::CreateGeneration, &json!({"prompt": "A page"}))
        .unwrap();
    let id = made["id"].as_str().unwrap();
    f.juice
        .call(JuiceOp::WaitForGeneration, &json!({"id": id}))
        .unwrap();
    for (url, expected) in [
        (
            "http://files.tryjuice.ai/gen/gen_0001.html",
            JuiceFailure::Unavailable,
        ),
        ("not a url", JuiceFailure::Unavailable),
        (
            "https://files.example.com/gen/gen_0001.html",
            JuiceFailure::Unavailable,
        ),
        (
            "https://tryjuice.ai.example.com/gen/gen_0001.html",
            JuiceFailure::Unavailable,
        ),
        (
            "https://user@files.tryjuice.ai/gen/gen_0001.html",
            JuiceFailure::Unavailable,
        ),
        (
            "https://files.tryjuice.ai/gen/gen_9999.html?sig=x",
            JuiceFailure::NotFound,
        ),
        (
            "https://files.tryjuice.ai/gen/gen_0001.html?sig=wrong",
            JuiceFailure::Unavailable,
        ),
    ] {
        assert_eq!(
            f.juice.fetch_design(url).unwrap_err().failure,
            expected,
            "{url}"
        );
    }
    f.fake.set_offline(true);
    assert_eq!(
        f.juice
            .fetch_design("https://files.tryjuice.ai/gen/gen_0001.html?sig=x")
            .unwrap_err()
            .failure,
        JuiceFailure::Unavailable
    );

    // An empty page or one that is not text is not a design.
    #[derive(Debug)]
    struct Body(Vec<u8>);
    impl HttpTransport for Body {
        fn send(
            &self,
            _req: &HttpRequest,
        ) -> Result<crate::http::HttpResponse, crate::http::TransportError> {
            Ok(crate::http::HttpResponse::new(200, self.0.clone()))
        }
    }
    for body in [b"  \n".to_vec(), vec![0xff, 0xfe]] {
        let juice = Juice::new(Arc::new(Body(body)), None);
        assert_eq!(
            juice
                .fetch_design("https://files.tryjuice.ai/x")
                .unwrap_err()
                .failure,
            JuiceFailure::Unavailable
        );
    }
}

#[test]
fn juice_is_in_use_from_sign_in_until_sign_out() {
    let f = fx();
    assert!(!f.juice.in_use());
    f.juice.set_api_key(KEY).unwrap();
    assert!(f.juice.in_use());
    // A store that cannot be read is not the same as never having signed in.
    f.vault.set_locked(true);
    assert!(f.juice.in_use());
    f.vault.set_locked(false);
    f.juice.sign_out().unwrap();
    assert!(!f.juice.in_use());
    assert!(!Juice::new(f.fake.clone(), None).in_use());
}
