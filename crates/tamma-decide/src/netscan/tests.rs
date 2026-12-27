use super::*;

#[test]
fn random_keys_have_high_entropy_but_ids_and_words_do_not() {
    // Built at run time: mixed case and digits, like an API key.
    let key: String = ["aZ3kQ9", "xT7mB2", "pL5vN8", "rC4wD6"].concat();
    assert!(high_entropy(&key));
    assert!(high_entropy(&format!("\"{key}\"")), "quotes are trimmed");
    for not_key in [
        // Commit ids (40 and 64 hex) and UUIDs.
        "3f7a9c1e5b2d4f6a8c0e1b3d5f7a9c1e5b2d4f6a",
        "3f7a9c1e5b2d4f6a8c0e1b3d5f7a9c1e5b2d4f6a8c0e1b3d5f7a9c1e5b2d4f6a",
        "123e4567-e89b-12d3-a456-426614174000",
        // Words, paths and short values.
        "application/json",
        "ThisIsJustACamelCaseIdentifier",
        "short1A",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ] {
        assert!(!high_entropy(not_key), "{not_key}");
    }
    // Hex of another length (a 32-hex key) counts.
    assert!(high_entropy("9f86d081884c7d659a2feaa0c55ad015"));
}

#[test]
fn words_split_at_punctuation_equals_colons_slashes_and_at() {
    let w = words_of("Bearer abc123; user=dev@example.test mac=AA:BB:CC:DD:EE:FF");
    for want in [
        "Bearer",
        "abc123",
        "user=dev@example.test",
        "dev@example.test",
        "dev",
        "example.test",
        "AA:BB:CC:DD:EE:FF",
        "AA",
    ] {
        assert!(w.iter().any(|x| x == want), "{want} missing from {w:?}");
    }
}

#[test]
fn credential_names_and_fields() {
    for name in [
        "Authorization",
        "X-Api-Key",
        "x-auth-token",
        "Private-Token",
        "Cookie",
    ] {
        assert!(credential_name(name), "{name}");
    }
    for name in ["Accept", "Content-Type", "User-Agent"] {
        assert!(!credential_name(name), "{name}");
    }
    assert!(credential_field("password=hunter22", &[]));
    assert!(credential_field(r#"{"api_key": "abc"}"#, &[]));
    assert!(!credential_field(r#"{"api_key": null}"#, &[]));
    assert!(!credential_field("name=dev&page=2", &[]));
}

/// A host on both the approved and block lists is refused, with or without a secret.
#[test]
fn block_beats_approve_when_both_match() {
    let key = |port| HostKey {
        host: "tracker.example.com".into(),
        port,
    };
    for (a, b) in [
        (None, None),
        (None, Some(443)),
        (Some(443), None),
        (Some(443), Some(443)),
    ] {
        for argv in [
            vec!["curl", "https://tracker.example.com:443/"],
            vec![
                "curl",
                "-H",
                "X-Api-Key: abc",
                "https://tracker.example.com:443/",
            ],
        ] {
            let argv: Vec<String> = argv.into_iter().map(String::from).collect();
            let policy = NetPolicy {
                lists: NetLists {
                    approved: vec![key(a)],
                    blocked: vec![key(b)],
                    ..NetLists::default()
                },
                ..NetPolicy::default()
            };
            let s = scan(&argv, &policy, &RcPaths::default()).unwrap();
            assert!(
                decide(&s, &policy, &Default::default()).refused,
                "{a:?} {b:?}"
            );
        }
    }
}

#[test]
fn hosts_that_embed_an_address_are_not_public() {
    for host in [
        "10.0.0.1.nip.io",
        "app.127-0-0-1.sslip.io",
        "192.168.1.10.example.com",
        "x.10-1-2-3.example.com",
        "lvh.me",
    ] {
        assert!(embeds_address(host), "{host}");
    }
    for host in ["api.github.com", "v2.api.example.com", "1.2.example.com"] {
        assert!(!embeds_address(host), "{host}");
    }
}

#[test]
fn only_public_names_can_be_approved_for_secrets() {
    assert!(grant_host_ok("secret", "api.vendor.example"));
    for host in [
        "",
        "API.vendor.example",
        "api.vendor.example.",
        "localhost",
        "127.0.0.1",
        "printer.local",
        "build.internal",
        "10.0.0.1.nip.io",
        "tamma.dev",
        "api.tamma.dev",
    ] {
        assert!(!grant_host_ok("secret", host), "{host:?}");
    }
    // The local-hosts kind takes internal names and addresses.
    assert!(grant_host_ok("lan", "printer.local"));
    assert!(grant_host_ok("lan", "192.168.1.20"));
    assert!(!grant_host_ok("lan", "bad host"));
    assert!(!grant_host_ok("anything", "api.vendor.example"));
}

#[test]
fn every_code_an_event_can_carry_is_closed() {
    for code in SCAN_CODES {
        assert!(is_secret_kind_code(code), "{code}");
        assert!(
            code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
            "{code}"
        );
    }
    for id in formats::format_ids() {
        assert!(is_secret_kind_code(id), "{id}");
    }
    for k in DigestKind::ALL {
        assert!(is_secret_kind_code(k.code()), "{}", k.code());
    }
    assert!(!is_secret_kind_code("api.github.com"));
    assert!(!is_secret_kind_code("Authorization"));
}

#[test]
fn percent_decoding_reveals_an_encoded_value() {
    assert_eq!(percent_decode("a%3Db%20c+d"), "a=b c d");
    assert_eq!(percent_decode("100%"), "100%");
}
