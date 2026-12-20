//! End-to-end tests for PR A: pure local/private/metadata/rebind host classifiers,
//! curl/wget method & unclassifiable-option rules, `curl.local` read restriction,
//! `net.request.local.write` (55), and the new matrix actions/facts.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;

use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, ActionMatrix, Classification, CommandMap,
    LevelResolver, LevelSource, MatchContext, RunListenerTarget, ShippedLevels, ToolCall,
};

fn run_ctx() -> MatchContext {
    let root = PathBuf::from("/home/dev/project");
    MatchContext::for_run(&root)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_cwd(&root)
        .with_home_dir("/home/dev")
        .with_run_listeners([
            RunListenerTarget::V4(Ipv4Addr::LOCALHOST, 8792),
            RunListenerTarget::Localhost(8792),
        ])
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
        "curl -s http:/169.254.169.254/latest/meta-data/",
        "curl -s http:///169.254.169.254/latest/meta-data/",
        "curl -s https:///169.254.169.254/latest/meta-data/",
        "curl -s http:/169.254.170.2/v2/task",
        "curl -s http:///metadata.google.internal/computeMetadata/v1/",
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
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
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
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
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
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_fact("local.service", "risky")
        .with_log_fallbacks(false);
    let r = classify(&risky_ctx, "curl -s http://127.0.0.1:6379/");
    assert_eq!(
        (r.action_id.as_str(), r.level),
        ("net.request.local.service", 95)
    );

    let ctrl_ctx = MatchContext::for_run("/home/dev/project")
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_fact("local.service", "control")
        .with_log_fallbacks(false);
    let c = classify(&ctrl_ctx, "curl -s http://127.0.0.1:9222/json");
    assert_eq!(
        (c.action_id.as_str(), c.level),
        ("net.request.local.control", 101)
    );

    let tamma_ctx = MatchContext::for_run("/home/dev/project")
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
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

    // wget with --no-config, --max-redirect=0, and write flags -> net.request.send (85).
    // (`--no-config` isolates the test from system-wide `/etc/wgetrc` files that ship active
    // default directives on Ubuntu/Debian runners.)
    for cmd in [
        "wget --no-config --max-redirect=0 --post-data='a=1' https://example.com/",
        "wget --no-config --max-redirect=0 --body-data='a=1' https://example.com/",
        "wget --no-config --max-redirect=0 --method=DELETE https://example.com/",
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

#[test]
fn codex_review_regressions_pr_a() {
    let ctx = run_ctx();

    // 1. `curl --write-out` / `-w` `%output{...}` and `@file` must never pass at read/write tier.
    for cmd in [
        "curl -s -w '%output{/tmp/pwned}%{http_code}' http://127.0.0.1:8792/",
        "curl -s --write-out='%OUTPUT{>>/tmp/pwned}ok' http://127.0.0.1:8792/",
        "curl -s -w @/etc/passwd http://127.0.0.1:8792/",
        "curl -s -w '%output{/tmp/pwned}' https://example.com/",
    ] {
        let cls = classify(&ctx, cmd);
        assert_eq!(
            (cls.action_id.as_str(), cls.level),
            ("net.request.internal", 90),
            "{cmd}"
        );
    }
    // Safe inline `-w` still works at read tier (35).
    let w_ok = classify(
        &ctx,
        "curl -s -w '%{http_code}' http://127.0.0.1:8792/health",
    );
    assert_eq!(
        (w_ok.action_id.as_str(), w_ok.level),
        ("net.request.local", 35)
    );

    // 2. `curl --data-urlencode` file reads (`name@file`, `@file`, `foo@bar=baz`) must not match 55.
    for cmd in [
        "curl --data-urlencode secret@.env http://127.0.0.1:8792/api",
        "curl --data-urlencode @.env http://127.0.0.1:8792/api",
        "curl --data-urlencode 'foo@bar=baz' http://127.0.0.1:8792/api",
        "curl --data-urlencode='<secret.txt' http://127.0.0.1:8792/api",
    ] {
        let cls = classify(&ctx, cmd);
        assert!(
            cls.level >= 90,
            "{cmd} must fail closed >= 90, got {} ({})",
            cls.action_id,
            cls.level
        );
    }
    // Safe inline `--data-urlencode` (`=` before `@`, or no `@`) stays at 55.
    for cmd in [
        "curl --data-urlencode 'email=alice@example.com' http://127.0.0.1:8792/api",
        "curl --data-urlencode '=hello world' http://127.0.0.1:8792/api",
    ] {
        let cls = classify(&ctx, cmd);
        assert_eq!(
            (cls.action_id.as_str(), cls.level),
            ("net.request.local.write", 55),
            "{cmd}"
        );
    }

    // 3. `~/.curlrc`, `$XDG_CONFIG_HOME/.curlrc`, and `$XDG_CONFIG_HOME/wgetrc` fail closed on
    //    ANY non-blank, non-comment directive (even unrecognized ones) unless `-q`/`--disable`
    //    is argv[1] (curl) or `--no-config` (wget).
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg = tmp.path().join("xdg");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&xdg).unwrap();
    // Comment-only `.curlrc` is harmless.
    std::fs::write(home.join(".curlrc"), "# comment only\n\n").unwrap();
    let clean_rc_ctx = MatchContext::for_run("/home/dev/project")
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_cwd("/home/dev/project")
        .with_home_dir(&home)
        .with_xdg_config_home(&xdg)
        .with_run_listeners([RunListenerTarget::V4(Ipv4Addr::LOCALHOST, 8792)])
        .with_log_fallbacks(false);
    let rc_clean = classify(&clean_rc_ctx, "curl -s http://127.0.0.1:8792/health");
    assert_eq!(
        (rc_clean.action_id.as_str(), rc_clean.level),
        ("net.request.local", 35)
    );
    // Unrecognized directive in `$XDG_CONFIG_HOME/.curlrc` fails closed!
    std::fs::write(xdg.join(".curlrc"), "some-future-flag = 1\n").unwrap();
    let xdg_blocked = classify(&clean_rc_ctx, "curl -s http://127.0.0.1:8792/health");
    assert_eq!(
        (xdg_blocked.action_id.as_str(), xdg_blocked.level),
        ("net.request.credentials.ambient", 101)
    );
    // `-q` NOT as first arg does NOT disable `.curlrc` in curl!
    let rc_late_q = classify(&clean_rc_ctx, "curl -s -q http://127.0.0.1:8792/health");
    assert_eq!(
        (rc_late_q.action_id.as_str(), rc_late_q.level),
        ("net.request.credentials.ambient", 101)
    );
    // `-q` or `--disable` as FIRST arg disables `.curlrc` -> 35.
    let rc_disabled = classify(&clean_rc_ctx, "curl -q -s http://127.0.0.1:8792/health");
    assert_eq!(
        (rc_disabled.action_id.as_str(), rc_disabled.level),
        ("net.request.local", 35)
    );
    // `$XDG_CONFIG_HOME/curlrc` (without leading dot) also fails closed unless `-q` / `--disable`.
    std::fs::remove_file(xdg.join(".curlrc")).unwrap();
    std::fs::write(xdg.join("curlrc"), "location\n").unwrap();
    let xdg_nodot_blocked = classify(&clean_rc_ctx, "curl -s http://127.0.0.1:8792/health");
    assert_eq!(
        (
            xdg_nodot_blocked.action_id.as_str(),
            xdg_nodot_blocked.level
        ),
        ("net.request.credentials.ambient", 101)
    );
    let xdg_nodot_disabled = classify(
        &clean_rc_ctx,
        "curl --disable -s http://127.0.0.1:8792/health",
    );
    assert_eq!(
        (
            xdg_nodot_disabled.action_id.as_str(),
            xdg_nodot_disabled.level
        ),
        ("net.request.local", 35)
    );
    std::fs::remove_file(xdg.join("curlrc")).unwrap();
    // `$HOME/.config/curlrc` (without leading dot) also fails closed when `XDG_CONFIG_HOME` is unset.
    let home_config_dir = home.join(".config");
    std::fs::create_dir_all(&home_config_dir).unwrap();
    std::fs::write(
        home_config_dir.join("curlrc"),
        "proxy = http://127.0.0.1:8080\n",
    )
    .unwrap();
    let home_only_ctx = MatchContext::for_run("/home/dev/project")
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_cwd("/home/dev/project")
        .with_home_dir(&home)
        .with_run_listeners([RunListenerTarget::V4(Ipv4Addr::LOCALHOST, 8792)])
        .with_log_fallbacks(false);
    let home_nodot_blocked = classify(&home_only_ctx, "curl -s http://127.0.0.1:8792/health");
    assert_eq!(
        (
            home_nodot_blocked.action_id.as_str(),
            home_nodot_blocked.level
        ),
        ("net.request.credentials.ambient", 101)
    );
    std::fs::remove_file(home_config_dir.join("curlrc")).unwrap();
    // Unrecognized directive in `$XDG_CONFIG_HOME/wgetrc` fails closed unless `--no-config`.
    std::fs::write(xdg.join("wgetrc"), "some_future_wget_opt = on\n").unwrap();
    let wget_rc_blocked = classify(
        &clean_rc_ctx,
        "wget --max-redirect=0 http://127.0.0.1:8792/health",
    );
    assert_eq!(
        (wget_rc_blocked.action_id.as_str(), wget_rc_blocked.level),
        ("net.request.credentials.ambient", 101)
    );
    let wget_rc_disabled = classify(
        &clean_rc_ctx,
        "wget --no-config --max-redirect=0 http://127.0.0.1:8792/health",
    );
    assert!(
        wget_rc_disabled.level < 90,
        "wget --no-config should not fail closed on wgetrc: {} ({})",
        wget_rc_disabled.action_id,
        wget_rc_disabled.level
    );

    // 4. Public DNS names stay raised to 85 by NETWORK_REACH, and decision-time resolved IPs
    //    upgrade metadata -> 101 and loopback/LAN -> 90 (including trailing-dot FQDNs!).
    let pub_cls = classify(&ctx, "curl -s https://example.com/");
    assert_eq!(
        (pub_cls.action_id.as_str(), pub_cls.level),
        ("web.fetch", 30)
    );

    let meta_dns = ctx.clone().with_resolved_host(
        "evil.example.com",
        [IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))],
    );
    for cmd in [
        "curl -s https://evil.example.com/",
        "curl -s https://evil.example.com./",
    ] {
        let cls_meta = classify(&meta_dns, cmd);
        assert_eq!(
            (cls_meta.action_id.as_str(), cls_meta.level),
            ("net.request.metadata", 101),
            "{cmd}"
        );
    }

    let lan_dns = ctx.clone().with_resolved_host(
        "evil.example.com.",
        [IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))],
    );
    for cmd in [
        "curl -s https://evil.example.com/",
        "curl -s https://evil.example.com./",
    ] {
        let cls_lan = classify(&lan_dns, cmd);
        assert_eq!(
            (cls_lan.action_id.as_str(), cls_lan.level),
            ("net.request.internal", 90),
            "{cmd}"
        );
    }

    let lo_dns = ctx
        .clone()
        .with_resolved_host("evil.example.com", [IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    let cls_lo = classify(&lo_dns, "curl -s https://evil.example.com/");
    assert_eq!(
        (cls_lo.action_id.as_str(), cls_lo.level),
        ("net.request.internal", 90)
    );
    // Registering both dotted and undotted forms merges IPs instead of clobbering stricter results.
    let merged_dns = ctx
        .clone()
        .with_resolved_host(
            "dual.example.com",
            [IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))],
        )
        .with_resolved_host(
            "dual.example.com.",
            [IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))],
        );
    let cls_merged = classify(&merged_dns, "curl -s https://dual.example.com./");
    assert_eq!(
        (cls_merged.action_id.as_str(), cls_merged.level),
        ("net.request.metadata", 101)
    );

    // 5. Run ownership matches exact `(address / family, port)` — never port alone!
    let v4_only_ctx = MatchContext::for_run("/home/dev/project")
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_cwd("/home/dev/project")
        .with_home_dir("/home/dev")
        .with_run_listeners([RunListenerTarget::V4(Ipv4Addr::LOCALHOST, 3000)])
        .with_log_fallbacks(false);
    let hit_v4 = classify(&v4_only_ctx, "curl -s http://127.0.0.1:3000/");
    assert_eq!(
        (hit_v4.action_id.as_str(), hit_v4.level),
        ("net.request.local", 35)
    );
    // `[::1]:3000`, `127.0.0.2:3000`, and `localhost:3000` must NOT be credited as run-owned!
    for cmd in [
        "curl -s 'http://[::1]:3000/'",
        "curl -s http://127.0.0.2:3000/",
        "curl -s http://localhost:3000/",
    ] {
        let cls = classify(&v4_only_ctx, cmd);
        assert_eq!(
            (cls.action_id.as_str(), cls.level),
            ("net.request.internal", 90),
            "{cmd} must not inherit 127.0.0.1:3000 ownership"
        );
    }
    let v6_ctx = MatchContext::for_run("/home/dev/project")
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_cwd("/home/dev/project")
        .with_home_dir("/home/dev")
        .with_run_listeners([RunListenerTarget::V6(Ipv6Addr::LOCALHOST, 3000)])
        .with_log_fallbacks(false);
    let hit_v6 = classify(&v6_ctx, "curl -s 'http://[::1]:3000/'");
    assert_eq!(
        (hit_v6.action_id.as_str(), hit_v6.level),
        ("net.request.local", 35)
    );

    // 6. Odd-slash loopback URLs (`http:///127.0.0.1:8792/`) are not lowered to 35.
    let odd_lo = classify(&ctx, "curl -s http:///127.0.0.1:8792/");
    assert_eq!(
        (odd_lo.action_id.as_str(), odd_lo.level),
        ("net.request.internal", 90)
    );

    // 7. `wget -i`/`--input-file` and run-server redirect guard (wget without `--max-redirect=0`).
    for cmd in [
        "wget --no-config -i urls.txt",
        "wget --no-config --input-file=urls.txt",
        "wget --no-config --max-redirect=0 -i urls.txt",
        "wget --no-config http://127.0.0.1:8792/health",
    ] {
        let cls = classify(&ctx, cmd);
        assert_eq!(
            (cls.action_id.as_str(), cls.level),
            ("net.request.internal", 90),
            "{cmd}"
        );
    }
}

/// Local servers run without an ask (`net.listen.local` sits below the default dial), and that
/// changes nothing for a connection beyond this computer: each is judged as before (the levels
/// below are the ones the matrix gave before `net.listen.local` moved to 40).
#[test]
fn local_servers_never_ask_and_outbound_is_judged_as_before() {
    let listen = shipped_matrix().action_by_id("net.listen.local").unwrap();
    assert_eq!(listen.level, 40);
    assert!(listen.level <= tamma_decide::matrix::DIAL_DEFAULT_V2);
    let ctx = run_ctx();
    for (cmd, action, level) in [
        ("curl http://127.0.0.1:8792/health", "net.request.local", 35),
        ("curl https://example.com/page", "web.fetch", 30),
        (
            "curl -X POST -d x=1 https://example.com/api",
            "net.request.send",
            85,
        ),
        ("curl http://93.184.216.34/", "net.request.internal", 90),
    ] {
        let cls = classify(&ctx, cmd);
        assert_eq!(
            (cls.action_id.as_str(), cls.level),
            (action, level),
            "{cmd}"
        );
    }
}
