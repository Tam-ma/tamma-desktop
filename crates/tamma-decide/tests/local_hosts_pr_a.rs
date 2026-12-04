//! End-to-end tests for PR A: pure local/private/metadata/rebind host classifiers,
//! curl/wget method & unclassifiable-option rules, `curl.local` read restriction,
//! `net.request.local.write` (55), and the new matrix actions/facts.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, ActionMatrix, Classification, CommandMap,
    LevelResolver, LevelSource, MatchContext, ShippedLevels, ToolCall,
};

fn run_ctx() -> MatchContext {
    let root = PathBuf::from("/home/dev/project");
    MatchContext::for_run(&root)
        .with_cwd(&root)
        .with_home_dir("/home/dev")
        .with_run_ports(vec![8792])
        .with_log_fallbacks(false)
}

fn classify(ctx: &MatchContext, cmd: &str) -> Classification {
    classify_call_with_map(
        shipped_matrix(),
        ctx,
        &ToolCall::Bash {
            command: cmd.to_owned(),
        },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    )
}

#[test]
fn metadata_and_link_local_always_ask_at_101() {
    let ctx = run_ctx();
    for cmd in [
        "curl -s http://169.254.169.254/latest/meta-data/",
        "curl -s http://169.254.170.2/v2/credentials",
        "curl -s http://169.254.1.1/",
        "curl -s http://169.254.43518/",
        "curl -s http://2852039166/",
        "curl -s http://100.100.100.200/latest/meta-data/",
        "curl -s http://168.63.129.16/metadata/instance",
        "curl -s 'http://[fe80::1]/'",
        "curl -s 'http://[fd00:ec2::254]/latest/meta-data/'",
        "curl -s 'http://[::ffff:169.254.169.254]/'",
        "curl -s 'http://[64:ff9b::169.254.169.254]/'",
        "curl -s 'http://[2002:a9fe:a9fe::1]/'",
        "curl -s http://metadata.google.internal/computeMetadata/v1/",
        "curl -s http://metadata.goog/computeMetadata/v1/",
        "curl -s http://169.254.169.254.nip.io/",
        "curl -s http://169-254-169-254.sslip.io/",
        "curl -s http://a9fea9fe.nip.io/",
        "curl -s http://7f000001.a9fea9fe.rbndr.us/",
        "curl -s http://fe80--1.sslip.io/",
        "curl -s http://fd00-ec2--254.sslip.io/",
        "wget --max-redirect=0 http://169.254.169.254/latest/meta-data/",
        "wget http://metadata.google.internal/",
    ] {
        let cls = classify(&ctx, cmd);
        assert_eq!(
            (cls.action_id.as_str(), cls.level),
            ("net.request.metadata", 101),
            "{cmd}"
        );
    }
}

#[test]
fn rebind_and_lan_and_obfuscated_loopback_hit_internal_90() {
    let ctx = run_ctx();
    for cmd in [
        // Rebinding names without metadata
        "curl -s http://127.0.0.1.nip.io:8792/",
        "curl -s http://10.0.0.1.sslip.io/",
        "curl -s http://127.0.0.1.xip.io/",
        "curl -s http://app.traefik.me/",
        "curl -s http://localtest.me:8792/",
        "curl -s http://app.lvh.me:8792/",
        "curl -s http://app.vcap.me:8792/",
        "curl -s http://app.local.gd:8792/",
        "curl -s http://sub.localhost:8792/",
        "curl -s http://make-1.2.3.4-rebind-127.0.0.1-rr.1u.ms/",
        "curl -s http://7f000001.08080808.rbndr.us/",
        // LAN & CGNAT & ULA & inet_aton & IPv6-unwrapped LAN
        "curl -s http://10.0.0.1/",
        "curl -s http://10.1/",
        "curl -s http://172.16.0.1/",
        "curl -s http://192.168.1.1/",
        "curl -s http://3232235777/",
        "curl -s http://0xc0.0xa8.1.1/",
        "curl -s http://100.64.0.1/",
        "curl -s 'http://[fc00::1]/'",
        "curl -s 'http://[fd12:3456::1]/'",
        "curl -s 'http://[::ffff:192.168.1.1]/'",
        "curl -s 'http://[64:ff9b::10.0.0.1]/'",
        "curl -s 'http://[2002:c0a8:0101::1]/'",
        "curl -s http://printer.local/",
        "curl -s http://nas.lan/",
        "curl -s http://router.home.arpa/",
        "curl -s http://api.internal/",
        "curl -s http://redis:6379/",
        // Obfuscated loopback and non-run-port loopback
        "curl -s http://127.1:8792/",
        "curl -s http://0177.0.0.1:8792/",
        "curl -s http://2130706433:8792/",
        "curl -s http://0.0.0.0:8792/",
        "curl -s http://127.0.0.1:9999/",
        // Unix sockets
        "curl -s --unix-socket /var/run/app.sock http://localhost/",
        "curl -s --abstract-unix-socket app http://localhost/",
    ] {
        let cls = classify(&ctx, cmd);
        assert_eq!(
            (cls.action_id.as_str(), cls.level),
            ("net.request.internal", 90),
            "{cmd}"
        );
    }
}

#[test]
fn curl_local_reads_vs_writes_and_other_service_tiers() {
    let ctx = run_ctx();

    // Run's own server: GET/HEAD -> net.request.local (35).
    for cmd in [
        "curl -s http://127.0.0.1:8792/api/health",
        "curl -sI http://localhost:8792/",
        "curl -X GET http://127.0.0.1:8792/api/health",
        "curl --request HEAD http://127.0.0.1:8792/",
    ] {
        let cls = classify(&ctx, cmd);
        assert_eq!(
            (cls.action_id.as_str(), cls.level),
            ("net.request.local", 35),
            "{cmd}"
        );
    }

    // Run's own server: writes -> net.request.local.write (55).
    for cmd in [
        "curl -s -X POST http://127.0.0.1:8792/api/items -d '{}'",
        "curl -s -XPOST http://localhost:8792/api/x -d '{}'",
        "curl -X PUT http://127.0.0.1:8792/api/items/1",
        "curl -X PATCH http://127.0.0.1:8792/api/items/1 -d '{\"a\":1}'",
        "curl -X DELETE http://127.0.0.1:8792/api/items/1",
        "curl --json '{\"a\":1}' http://127.0.0.1:8792/api/items",
        "curl -G -d 'q=1' http://127.0.0.1:8792/api/search",
        "curl -X GET -X POST http://127.0.0.1:8792/api/items",
    ] {
        let cls = classify(&ctx, cmd);
        assert_eq!(
            (cls.action_id.as_str(), cls.level),
            ("net.request.local.write", 55),
            "{cmd}"
        );
    }

    // Project server: GET -> 50, write -> net.request.send (85).
    let proj_ctx = MatchContext::for_run("/home/dev/project")
        .with_fact("local.service", "project")
        .with_log_fallbacks(false);
    let p_get = classify(&proj_ctx, "curl -s http://127.0.0.1:3000/health");
    assert_eq!(
        (p_get.action_id.as_str(), p_get.level),
        ("net.request.local.project", 50)
    );
    let p_post = classify(
        &proj_ctx,
        "curl -s -X POST http://127.0.0.1:3000/api -d '{}'",
    );
    assert_eq!(
        (p_post.action_id.as_str(), p_post.level),
        ("net.request.send", 85)
    );

    // Other identified local service: GET -> 80 (owner undecided), write -> 85.
    let other_ctx = MatchContext::for_run("/home/dev/project")
        .with_fact("local.service", "other")
        .with_log_fallbacks(false);
    let o_get = classify(&other_ctx, "curl -s http://127.0.0.1:4000/status");
    assert_eq!(
        (o_get.action_id.as_str(), o_get.level),
        ("net.request.local.other", 80)
    );
    let o_post = classify(&other_ctx, "curl -s -X POST http://127.0.0.1:4000/api");
    assert_eq!(
        (o_post.action_id.as_str(), o_post.level),
        ("net.request.send", 85)
    );

    // Risky -> 95, Control -> 101, Tamma -> 101 (locked).
    let risky_ctx = MatchContext::for_run("/home/dev/project")
        .with_fact("local.service", "risky")
        .with_log_fallbacks(false);
    let r = classify(&risky_ctx, "curl -s http://127.0.0.1:6379/");
    assert_eq!(
        (r.action_id.as_str(), r.level),
        ("net.request.local.service", 95)
    );

    let ctrl_ctx = MatchContext::for_run("/home/dev/project")
        .with_fact("local.service", "control")
        .with_log_fallbacks(false);
    let c = classify(&ctrl_ctx, "curl -s http://127.0.0.1:9222/json");
    assert_eq!(
        (c.action_id.as_str(), c.level),
        ("net.request.local.control", 101)
    );

    let tamma_ctx = MatchContext::for_run("/home/dev/project")
        .with_fact("local.service", "tamma")
        .with_log_fallbacks(false);
    #[derive(Debug)]
    struct PermissiveResolver;
    impl LevelResolver for PermissiveResolver {
        fn effective_level(&self, _m: &ActionMatrix, _id: &str) -> Option<(u8, LevelSource)> {
            Some((1, LevelSource::Override))
        }
    }
    let t = classify_call_with_map(
        shipped_matrix(),
        &tamma_ctx,
        &ToolCall::Bash {
            command: "curl -s http://127.0.0.1:7777/".into(),
        },
        CommandMap::builtin_ref(),
        &PermissiveResolver,
    );
    assert_eq!(
        (t.action_id.as_str(), t.level),
        ("net.request.local.tamma", 101)
    );
    assert_eq!(t.level_source, LevelSource::Shipped);
}

#[test]
fn unclassifiable_curl_and_wget_options_hit_internal_90() {
    let ctx = run_ctx();
    for cmd in [
        "curl -K cfg.txt http://127.0.0.1:8792/",
        "curl --config=cfg.txt http://127.0.0.1:8792/",
        "curl http://127.0.0.1:8792/ -: http://127.0.0.1:8792/",
        "curl --next http://127.0.0.1:8792/",
        "curl --connect-to example.com:80:127.0.0.1:8792 http://example.com/",
        "curl --resolve example.com:80:127.0.0.1 http://example.com/",
        "curl -x http://127.0.0.1:8080 https://example.com/",
        "curl --proxy http://127.0.0.1:8080 https://example.com/",
        "curl --preproxy socks5://127.0.0.1:1080 https://example.com/",
        "curl --socks5 127.0.0.1:1080 https://example.com/",
        "curl --interface eth0 https://example.com/",
        "curl --dns-servers 1.1.1.1 https://example.com/",
        "curl --doh-url https://dns.example/dns-query https://example.com/",
        "curl -L http://127.0.0.1:8792/",
        "curl -sL https://example.com/",
        "curl --location-trusted https://example.com/",
        "curl 'http://127.0.0.1:8792/{a,b}'",
        "curl 'http://127.0.0.1:8792/api?a[0]=1'",
        "curl gopher://127.0.0.1:6379/_INFO",
        "CURL_HOME=/tmp curl http://127.0.0.1:8792/",
        "HOME=/tmp curl http://127.0.0.1:8792/",
        "XDG_CONFIG_HOME=/tmp curl http://127.0.0.1:8792/",
        "http_proxy=http://127.0.0.1:8080 curl https://example.com/",
        "HTTPS_PROXY=http://127.0.0.1:8080 curl https://example.com/",
        "NO_PROXY=localhost curl https://example.com/",
        // wget unclassifiable and missing --max-redirect=0 outside run server
        "wget https://example.com/",
        "wget -e use_proxy=yes --max-redirect=0 http://127.0.0.1:8792/",
        "wget --config=/tmp/rc --max-redirect=0 http://127.0.0.1:8792/",
        "WGETRC=/tmp/rc wget http://127.0.0.1:8792/",
        "wget -rH --max-redirect=0 http://127.0.0.1:8792/",
        "wget -m -H --max-redirect=0 http://127.0.0.1:8792/",
    ] {
        let cls = classify(&ctx, cmd);
        assert!(
            cls.level >= 90,
            "{cmd} expected >= 90, got {} ({})",
            cls.action_id,
            cls.level
        );
    }

    // `-g` disables URL globbing on run's own server.
    let g_ok = classify(&ctx, "curl -g 'http://127.0.0.1:8792/api?a[0]=1'");
    assert_eq!(
        (g_ok.action_id.as_str(), g_ok.level),
        ("net.request.local", 35)
    );

    // wget with --max-redirect=0 and write flags -> net.request.send (85).
    for cmd in [
        "wget --max-redirect=0 --post-data='a=1' https://example.com/",
        "wget --max-redirect=0 --body-data='a=1' https://example.com/",
        "wget --max-redirect=0 --method=DELETE https://example.com/",
    ] {
        let cls = classify(&ctx, cmd);
        assert_eq!(
            (cls.action_id.as_str(), cls.level),
            ("net.request.send", 85),
            "{cmd}"
        );
    }
}

#[test]
fn url_host_when_unknown_is_unknown() {
    let m = shipped_matrix();
    let spec = m.facts.get("url.host").expect("url.host fact must exist");
    assert_eq!(spec.when_unknown, "unknown");
    let svc = m
        .facts
        .get("local.service")
        .expect("local.service fact must exist");
    assert_eq!(svc.when_unknown, "unidentified");
}
