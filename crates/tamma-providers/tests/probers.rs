//! Wave 13D: quiet Tier-1 quota probes, passive Tier-2 header rollups and explicit model
//! discovery for the direct HTTP drivers, against real loopback HTTP servers (no external
//! network). Every probe is a read-only `GET`; the bound credential never leaks.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{json, Value};
use tamma_providers::driver::{DriverContext, ErrorKind, ProviderDriver};
use tamma_providers::drivers::{HttpApi, HttpApiDriver, HttpLimits};
use tamma_providers::launch_env::LaunchEnv;
use tamma_providers::profiles::ProfileLayout;
use tamma_providers::registry::{InstanceSpec, Registry};
use tamma_providers::usage::{Provenance, UsageState, WindowKind};

const CANARY: &str = "canary-bound-value-13d";
const WAIT: Duration = Duration::from_secs(10);

fn mk_ctx(driver: &str, config: Value, bound: Option<&str>) -> (tempfile::TempDir, DriverContext) {
    let tmp = tempfile::tempdir().unwrap();
    let layout = ProfileLayout::new(tmp.path().join("providers")).unwrap();
    let mut reg = Registry::default();
    let inst = reg
        .create(
            InstanceSpec {
                instance_id: "inst-13d".into(),
                driver: driver.into(),
                config: Some(config),
                ..InstanceSpec::default()
            },
            1,
        )
        .unwrap()
        .clone();
    let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
    let env = LaunchEnv::build(&inst, &profile, &[], bound);
    let ctx = DriverContext {
        instance: inst,
        env,
        profile_root: profile.root,
        cwd: None,
        mcp_servers: Vec::new(),
        agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
        sandbox_write_roots: Vec::new(),
        read_roots: Vec::new(),
        dial: None,
    };
    (tmp, ctx)
}

struct Reply {
    status: u16,
    body: String,
    headers: Vec<(&'static str, &'static str)>,
}

fn ok(body: Value) -> Reply {
    Reply {
        status: 200,
        body: body.to_string(),
        headers: Vec::new(),
    }
}

#[derive(Debug)]
struct Seen {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Answers one request per reply, in order, on a blocking loopback socket.
fn serve(replies: Vec<Reply>) -> (String, mpsc::Receiver<Seen>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for reply in replies {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            sock.set_read_timeout(Some(WAIT)).unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0_u8; 4096];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                match sock.read(&mut tmp) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                }
            }
            let head = String::from_utf8_lossy(&buf).into_owned();
            let mut lines = head.split("\r\n");
            let mut start = lines.next().unwrap_or_default().split(' ');
            let seen = Seen {
                method: start.next().unwrap_or_default().to_owned(),
                path: start.next().unwrap_or_default().to_owned(),
                headers: lines
                    .filter_map(|l| l.split_once(':'))
                    .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
                    .collect(),
            };
            let _ = tx.send(seen);
            let mut out = format!(
                "HTTP/1.1 {} Mock\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n",
                reply.status,
                reply.body.len()
            );
            for (k, v) in &reply.headers {
                out.push_str(&format!("{k}: {v}\r\n"));
            }
            out.push_str("\r\n");
            out.push_str(&reply.body);
            let _ = sock.write_all(out.as_bytes());
            let _ = sock.flush();
        }
    });
    (format!("http://{addr}"), rx)
}

fn seen(rx: &mpsc::Receiver<Seen>) -> Seen {
    rx.recv_timeout(WAIT).expect("the server saw a request")
}

fn driver(api: HttpApi) -> HttpApiDriver {
    HttpApiDriver::new(api).with_limits(HttpLimits {
        connect_timeout: Duration::from_secs(5),
        turn_timeout: Duration::from_secs(10),
        idle_timeout: Duration::from_secs(10),
        probe_timeout: Duration::from_secs(5),
    })
}

#[test]
fn openrouter_probes_key_credits_and_discovers_models() {
    let key = json!({"data": {"usage": 2.5, "limit": 10.0, "limit_remaining": 7.5,
        "limit_reset": "monthly", "is_free_tier": false}});
    let models = json!({"data": [{"id": "anthropic/claude-sonnet"}, {"id": "openai/gpt-x"}]});
    let (base, rx) = serve(vec![ok(key), ok(models)]);
    let (_t, ctx) = mk_ctx(
        "openrouter",
        json!({"base_url": format!("{base}/api")}),
        Some(CANARY),
    );
    let d = driver(HttpApi::OpenRouter);
    assert!(d.capabilities(&ctx).usage_probe);

    let snap = d.probe_usage(&ctx).unwrap();
    let req = seen(&rx);
    assert_eq!(
        (req.method.as_str(), req.path.as_str()),
        ("GET", "/api/v1/auth/key")
    );
    assert!(req.header("authorization").is_some());
    assert_eq!(snap.source, Provenance::UpstreamProbe);
    assert_eq!(snap.windows.len(), 1);
    let w = &snap.windows[0];
    assert_eq!((w.id.as_str(), w.kind), ("credits", WindowKind::Monthly));
    assert!((w.used_percent - 25.0).abs() < 1e-9);
    assert_eq!(snap.zero_spend_cap, Some(false));
    assert_eq!(snap.runtime.as_ref().unwrap()["limit_usd"], 10.0);
    assert!(!format!("{snap:?}").contains(CANARY));

    let ids = d.discover_models(&ctx).unwrap();
    assert_eq!(seen(&rx).path, "/api/v1/models");
    assert_eq!(ids, vec!["anthropic/claude-sonnet", "openai/gpt-x"]);
}

#[test]
fn openrouter_unlimited_key_reports_runtime_without_windows() {
    let (base, _rx) = serve(vec![ok(json!({"data": {"usage": 1.0, "limit": null}}))]);
    let (_t, ctx) = mk_ctx(
        "openrouter",
        json!({"base_url": format!("{base}/api")}),
        Some(CANARY),
    );
    let snap = driver(HttpApi::OpenRouter).probe_usage(&ctx).unwrap();
    assert!(snap.windows.is_empty());
    assert_eq!(snap.zero_spend_cap, None);
}

#[test]
fn ollama_probe_collects_runtime_metadata_and_tags() {
    let version = json!({"version": "0.9.1"});
    let ps = json!({"models": [{"name": "llama3:8b", "size_vram": 5_000_000_000_u64}]});
    let tags = json!({"models": [{"name": "llama3:8b"}, {"name": "qwen3:4b"}]});
    let (base, rx) = serve(vec![ok(version), ok(ps), ok(tags)]);
    let (_t, ctx) = mk_ctx("ollama", json!({"base_url": base}), None);
    let d = driver(HttpApi::Ollama);

    let snap = d.probe_usage(&ctx).unwrap();
    assert_eq!(seen(&rx).path, "/api/version");
    assert_eq!(seen(&rx).path, "/api/ps");
    assert!(!snap.full, "local runtime snapshots never clear Tier 1");
    assert!(snap.windows.is_empty());
    let runtime = snap.runtime.unwrap();
    assert_eq!(runtime["version"], "0.9.1");

    assert_eq!(
        d.discover_models(&ctx).unwrap(),
        vec!["llama3:8b", "qwen3:4b"]
    );
    assert_eq!(seen(&rx).path, "/api/tags");
}

#[test]
fn lmstudio_probe_counts_available_models() {
    let models = json!({"data": [{"id": "qwen3-8b"}, {"id": "gemma-3"}]});
    let (base, rx) = serve(vec![ok(models)]);
    let (_t, ctx) = mk_ctx("lmstudio", json!({"base_url": base}), None);
    let snap = driver(HttpApi::LmStudio).probe_usage(&ctx).unwrap();
    assert_eq!(seen(&rx).path, "/v1/models");
    assert_eq!(snap.runtime.unwrap()["models_available"], 2);
}

#[test]
fn anthropic_models_read_rolls_up_passive_rate_limit_headers() {
    let reply = Reply {
        status: 200,
        body: json!({"data": [{"id": "claude-a"}]}).to_string(),
        headers: vec![
            ("anthropic-ratelimit-requests-limit", "100"),
            ("anthropic-ratelimit-requests-remaining", "40"),
            ("anthropic-ratelimit-tokens-limit", "1000"),
            ("anthropic-ratelimit-tokens-remaining", "900"),
        ],
    };
    let (base, rx) = serve(vec![reply]);
    let (_t, ctx) = mk_ctx("anthropicApi", json!({"base_url": base}), Some(CANARY));
    let snap = driver(HttpApi::Anthropic).probe_usage(&ctx).unwrap();
    let req = seen(&rx);
    assert_eq!(
        (req.method.as_str(), req.path.as_str()),
        ("GET", "/v1/models")
    );
    assert!(req.header("x-api-key").is_some());
    assert!(req.header("anthropic-version").is_some());
    assert_eq!(snap.source, Provenance::PassiveTelemetry);
    let requests = snap
        .windows
        .iter()
        .find(|w| w.id == "passive:requests")
        .unwrap();
    assert!((requests.used_percent - 60.0).abs() < 1e-9);

    // The reducer files the rollup under Tier 2 and keeps Tier 1 unsupported.
    let mut state = UsageState::default();
    state.apply_probe(snap, 0).unwrap();
    let v = serde_json::to_value(&state).unwrap();
    assert!(v.to_string().contains("passive:requests"));
    assert!(!v.to_string().contains(CANARY));
}

#[test]
fn openai_models_read_rolls_up_passive_headers_and_discovers() {
    let headers = vec![
        ("x-ratelimit-limit-requests", "500"),
        ("x-ratelimit-remaining-requests", "499"),
    ];
    let body = json!({"data": [{"id": "gpt-a"}, {"id": "gpt-b"}]});
    let (base, rx) = serve(vec![
        Reply {
            status: 200,
            body: body.to_string(),
            headers,
        },
        ok(body),
    ]);
    let (_t, ctx) = mk_ctx("openaiApi", json!({"base_url": base}), Some(CANARY));
    let d = driver(HttpApi::OpenAi);
    let snap = d.probe_usage(&ctx).unwrap();
    assert_eq!(seen(&rx).path, "/v1/models");
    assert_eq!(snap.source, Provenance::PassiveTelemetry);
    assert_eq!(snap.windows.len(), 1);
    assert_eq!(d.discover_models(&ctx).unwrap(), vec!["gpt-a", "gpt-b"]);
}

#[test]
fn probe_errors_are_classified_without_leaking_the_credential() {
    let (base, _rx) = serve(vec![Reply {
        status: 401,
        body: json!({"error": {"message": "invalid key"}}).to_string(),
        headers: Vec::new(),
    }]);
    let (_t, ctx) = mk_ctx(
        "openrouter",
        json!({"base_url": format!("{base}/api")}),
        Some(CANARY),
    );
    let err = driver(HttpApi::OpenRouter).probe_usage(&ctx).unwrap_err();
    assert_eq!(err.kind, ErrorKind::AuthExpired, "{err:?}");
    assert!(!format!("{err:?}").contains(CANARY));

    // No credential bound: refused before any network effect.
    let (_t2, unbound) = mk_ctx("openaiApi", json!({"base_url": "http://192.0.2.1:9"}), None);
    let err = driver(HttpApi::OpenAi).probe_usage(&unbound).unwrap_err();
    assert_eq!(err.kind, ErrorKind::AuthExpired);
}

#[test]
fn claude_usage_fixture_preserves_window_percentages_and_reset_times() {
    let frame: Value =
        serde_json::from_str(include_str!("fixtures/claude-get-usage.json")).unwrap();
    let body = &frame["response"]["response"];
    let read = tamma_providers::probers::claude_usage_snapshot(body, 42).unwrap();
    assert_eq!(read.checked_at_ms, 42);
    assert_eq!(read.windows.len(), 2);
    assert_eq!(read.windows[0].kind, WindowKind::Session);
    assert_eq!(read.windows[0].used_percent, 12.0);
    assert_eq!(read.windows[0].resets_at_ms, Some(1784385540000));
    assert_eq!(read.windows[1].kind, WindowKind::Weekly);
    assert_eq!(read.windows[1].used_percent, 45.5);
    assert_eq!(read.windows[1].resets_at_ms, Some(1784710800000));
}

#[test]
fn claude_usage_snapshot_parses_per_model_weekly_limits_and_skips_missing_or_non_model_keys() {
    let body = serde_json::json!({
        "rate_limits_available": true,
        "rate_limits": {
            "five_hour": { "utilization": 10, "resets_at": "2026-07-18T14:39:00Z" },
            "seven_day": { "utilization": 40, "resets_at": "2026-07-22T09:00:00Z" },
            "seven_day_sonnet": { "utilization": 25.5, "resets_at": "2026-07-23T12:00:00Z" },
            "seven_day_opus": { "utilization": 82, "resets_at": null },
            "seven_day_haiku": { "utilization": null, "resets_at": "2026-07-24T00:00:00Z" },
            "seven_day_oauth_apps": { "utilization": 99, "resets_at": "2026-07-22T09:00:00Z" },
            "seven_day_cowork": { "utilization": 50, "resets_at": "2026-07-22T09:00:00Z" }
        }
    });
    let read = tamma_providers::probers::claude_usage_snapshot(&body, 100).unwrap();
    // 5h + 7d + opus + sonnet (haiku omitted because utilization is null; oauth_apps & cowork skipped).
    assert_eq!(read.windows.len(), 4);
    assert_eq!(read.windows[2].id, "weekly:opus");
    assert_eq!(read.windows[2].kind, WindowKind::Weekly);
    assert_eq!(read.windows[2].label, "Opus weekly");
    assert_eq!(read.windows[2].used_percent, 82.0);
    assert_eq!(read.windows[2].resets_at_ms, None);
    assert_eq!(read.windows[2].model_scope.as_deref(), Some("opus"));
    assert!(read.windows[2].applies_to(Some("claude-opus-4-6")));
    assert!(!read.windows[2].applies_to(Some("claude-sonnet-4-6")));

    assert_eq!(read.windows[3].id, "weekly:sonnet");
    assert_eq!(read.windows[3].kind, WindowKind::Weekly);
    assert_eq!(read.windows[3].label, "Sonnet weekly");
    assert_eq!(read.windows[3].used_percent, 25.5);
    assert_eq!(read.windows[3].resets_at_ms, Some(1784808000000));
    assert_eq!(read.windows[3].model_scope.as_deref(), Some("sonnet"));
    assert!(read.windows[3].applies_to(Some("claude-sonnet-4-6")));
    assert!(!read.windows[3].applies_to(Some("claude-opus-4-6")));
}
