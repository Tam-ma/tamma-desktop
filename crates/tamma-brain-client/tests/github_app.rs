//! The Tamma Desktop GitHub App against the loopback mock gateway: install-ticket
//! confirmation (loopback redirect and typed code), bindings that follow projects, the event
//! long-poll with acknowledgement and a persisted cursor, gap → reconcile, routing by
//! repository id, disconnect, and that only ids ever reach the gateway.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tamma_brain_client::github::GitHubEvent;
use tamma_brain_client::mock::MockBrain;
use tamma_brain_client::protocol::ErrorCode;
use tamma_brain_client::{
    BrainConfig, BrainService, CallOutcome, ConfigureParams, ExactCallExecutor, GithubApp,
    GithubAppConfig, GithubHost, LocalRepo, RegisterParams, StepContext,
};

const PROJECT_A: &str = "Secret Project Alpha";
const PROJECT_B: &str = "Hidden Beta Folder";
const REPO_A: &str = "acme-private/alpha-repo";
const REPO_B: &str = "acme-private/beta-repo";

#[derive(Debug, Default)]
struct NoExec;

impl ExactCallExecutor for NoExec {
    fn execute(
        &self,
        _ctx: &StepContext<'_>,
        _call: &tamma_brain_client::protocol::ExactCall,
    ) -> CallOutcome {
        CallOutcome::default()
    }
}

#[derive(Debug, Default)]
struct FakeHost {
    projects: Mutex<Vec<LocalRepo>>,
    ids: Mutex<HashMap<String, u64>>,
    delivered: Mutex<Vec<(String, GitHubEvent)>>,
    reconciled: Mutex<Vec<Vec<String>>>,
    /// Makes listing projects / reconciling take this long (to land a reset in the middle).
    slow_projects: Mutex<Duration>,
    slow_reconcile: Mutex<Duration>,
    project_lookups: Mutex<usize>,
}

impl FakeHost {
    fn add(&self, project_id: &str, name: &str, repo: &str, id: u64) {
        self.projects.lock().unwrap().push(LocalRepo {
            project_id: project_id.into(),
            project_name: name.into(),
            repo: repo.into(),
        });
        self.ids.lock().unwrap().insert(repo.into(), id);
    }

    fn remove(&self, project_id: &str) {
        self.projects
            .lock()
            .unwrap()
            .retain(|p| p.project_id != project_id);
    }

    fn delivered(&self) -> Vec<(String, GitHubEvent)> {
        self.delivered.lock().unwrap().clone()
    }

    fn reconciles(&self) -> usize {
        self.reconciled.lock().unwrap().len()
    }
}

impl GithubHost for FakeHost {
    fn github_projects(&self) -> Vec<LocalRepo> {
        *self.project_lookups.lock().unwrap() += 1;
        let slow = *self.slow_projects.lock().unwrap();
        std::thread::sleep(slow);
        self.projects.lock().unwrap().clone()
    }

    fn repo_id(&self, _project_id: &str, repo: &str) -> Result<u64, String> {
        self.ids
            .lock()
            .unwrap()
            .get(repo)
            .copied()
            .ok_or_else(|| "Your GitHub sign-in can't see this repository.".into())
    }

    fn deliver(&self, batch: &[(String, GitHubEvent)]) {
        self.delivered.lock().unwrap().extend_from_slice(batch);
    }

    fn reconcile(&self, project_ids: &[String]) {
        self.reconciled.lock().unwrap().push(project_ids.to_vec());
        let slow = *self.slow_reconcile.lock().unwrap();
        std::thread::sleep(slow);
    }
}

fn seat() -> String {
    // A throwaway seat value, made fresh for every test.
    let claims = tamma_brain_client::device::b64e(
        json!({"tid": "tenant-1", "sub": uuid::Uuid::new_v4().to_string(), "seat_tier": "pro"})
            .to_string()
            .as_bytes(),
    );
    ["h.", claims.as_str(), ".s"].concat()
}

fn fast() -> GithubAppConfig {
    GithubAppConfig {
        long_wait_s: 1,
        plain_interval: Duration::from_millis(50),
        timeouts_before_plain: 3,
        plain_for: Duration::from_secs(5),
        backoff_base: Duration::from_millis(10),
        backoff_max: Duration::from_millis(50),
        sync_every: Duration::from_secs(3600),
        sync_retry: Duration::from_millis(200),
        idle_check: Duration::from_millis(30),
        connect_timeout: Duration::from_secs(60),
    }
}

struct Fx {
    mock: MockBrain,
    brain: Arc<BrainService>,
    host: Arc<FakeHost>,
    _dir: tempfile::TempDir,
}

async fn fx() -> Fx {
    fx_with(false).await
}

/// A signed-in, registered app; `borrowed` turns `TAMMA_BORROWED_SEAT` mode on.
async fn fx_with(borrowed: bool) -> Fx {
    let seat = seat();
    let mock = MockBrain::start(&seat, "unused-marker").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = BrainConfig::new(dir.path().join("brain"));
    cfg.borrowed_seat = borrowed;
    let brain = BrainService::open(cfg, Arc::new(NoExec)).unwrap();
    brain
        .configure(ConfigureParams {
            tamma_ai_enabled: Some(true),
            brain_url: Some(mock.url()),
            engine: None,
        })
        .unwrap();
    brain.accept_workflow_consent().unwrap();
    brain
        .set_session(serde_json::from_value(json!({"seat_jwt": seat})).unwrap())
        .await
        .unwrap();
    brain
        .register_device(RegisterParams::default())
        .await
        .unwrap();
    Fx {
        mock,
        brain: Arc::new(brain),
        host: Arc::new(FakeHost::default()),
        _dir: dir,
    }
}

impl Fx {
    /// The current seat's storage key.
    fn key(&self) -> String {
        self.brain
            .github_seat_key()
            .expect("a seat with tid and sub")
    }

    fn app(&self, cfg: GithubAppConfig) -> Arc<GithubApp> {
        GithubApp::new(self.brain.clone(), self.host.clone(), cfg)
    }

    /// Connects installation 77 through a typed code.
    async fn connect(&self, app: &Arc<GithubApp>, repos: &[u64]) {
        let ticket = self.mock.github_ticket(77, repos);
        let v = app.connect_code(&ticket.to_lowercase()).await.unwrap();
        assert_eq!(v["status"], "connected", "{v}");
    }
}

async fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..250 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for: {what}");
}

fn event(kind: &str, action: &str, repo_id: u64, number: u64) -> Value {
    json!({
        "delivery_id": uuid::Uuid::new_v4().to_string(),
        "installation_id": 77,
        "repo_id": repo_id,
        "event": kind,
        "action": action,
        "number": number,
        "sender_id": 5,
        "received_at_ms": 1_700_000_000_000u64,
    })
}

#[tokio::test]
async fn connect_confirms_the_ticket_from_the_loopback_redirect() {
    let fx = fx().await;
    fx.host.add("p-a", PROJECT_A, REPO_A, 1001);
    let app = fx.app(fast());
    app.start();

    let v = app.connect_start().await.unwrap();
    assert_eq!(v["status"], "waiting", "{v}");
    assert_eq!(v["needs_code"], false);
    assert!(v["install_url"]
        .as_str()
        .unwrap()
        .starts_with("https://github.com/apps/"));
    // A second click returns the same pending attempt.
    let again = app.connect_start().await.unwrap();
    assert_eq!(again["connect_id"], v["connect_id"]);
    let port = fx.mock.github_install_ports()[0].expect("install called with a port");
    assert!(port >= 1024);
    // Tamma's own port while it listens: a turn starting now keeps commands off it.
    assert!(tamma_core::tamma_ports::registered_tamma_ports().contains(&port));

    // Something else on the port is refused and does not end the attempt.
    let http = reqwest::Client::new();
    let stray = http
        .get(format!("http://127.0.0.1:{port}/favicon.ico"))
        .send()
        .await
        .unwrap();
    assert_eq!(stray.status(), 404);

    // GitHub's callback redirects the browser to the loopback listener with the ticket.
    let ticket = fx.mock.github_ticket(77, &[1001]);
    let page = http
        .get(format!(
            "http://127.0.0.1:{port}/github/linked?ticket={ticket}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 200);
    assert_eq!(page.headers()["cache-control"], "no-store");
    assert_eq!(page.headers()["referrer-policy"], "no-referrer");
    let text = page.text().await.unwrap();
    assert!(text.contains("close this tab"), "{text}");
    assert!(!text.contains("<script"));

    let s = app.status().unwrap();
    assert_eq!(s["connected"], true, "{s}");
    assert_eq!(s["installation_id"], 77);
    assert_eq!(s["connect"]["status"], "connected");
    // The project's repo gets bound and the first poll starts.
    eventually("repo bound", || {
        fx.mock.github_bindings() == vec![(77, 1001)]
    })
    .await;
    eventually("polling", || app.status().unwrap()["updates"] == "live").await;

    // The same ticket cannot be used twice.
    let v = app.connect_code(&ticket).await.unwrap();
    assert_eq!(v["status"], "failed");
    assert!(v["message"]
        .as_str()
        .unwrap()
        .contains("expired or was already used"));
    app.shutdown(Duration::from_secs(2)).await;
}

#[tokio::test]
async fn typed_codes_are_checked_and_attempts_expire_or_cancel() {
    let fx = fx().await;
    let mut cfg = fast();
    cfg.connect_timeout = Duration::from_millis(150);
    let app = fx.app(cfg);

    let v = app.connect_code("not a code").await.unwrap();
    assert_eq!(v["status"], "failed");
    assert!(v["message"]
        .as_str()
        .unwrap()
        .contains("ten letters and numbers"));
    let v = app.connect_code("ZZZZZ-99999").await.unwrap();
    assert!(v["message"]
        .as_str()
        .unwrap()
        .contains("expired or was already used"));
    assert_eq!(app.status().unwrap()["connected"], false);

    let v = app.connect_start().await.unwrap();
    assert_eq!(v["status"], "waiting");
    eventually("expired", || {
        app.status().unwrap()["connect"]["status"] == "expired"
    })
    .await;
    let s = app.status().unwrap();
    assert!(s["connect"]["message"]
        .as_str()
        .unwrap()
        .contains("in time"));
    assert!(s["connect"]["install_url"].is_null());

    let v = app.connect_start().await.unwrap();
    assert_eq!(v["status"], "waiting");
    let s = app.connect_cancel().unwrap();
    assert_eq!(s["cancelled"], true);
    assert_eq!(s["connect"]["status"], "cancelled");

    // The gateway refusing the seat ends the attempt with plain words, not the server's.
    fx.mock.inject(
        "/v2/github/install",
        403,
        ErrorCode::EntitlementTammaAiRequired,
    );
    let v = app.connect_start().await.unwrap();
    assert_eq!(v["status"], "failed");
    assert!(v["message"].as_str().unwrap().contains("Tamma AI seat"));

    // Signed-out or switched-off Tamma AI never reaches the gateway.
    let before = fx.mock.request_count();
    fx.brain
        .configure(ConfigureParams {
            tamma_ai_enabled: Some(false),
            brain_url: None,
            engine: None,
        })
        .unwrap();
    let v = app.connect_start().await.unwrap();
    assert!(v["message"].as_str().unwrap().contains("Turn on Tamma AI"));
    assert_eq!(fx.mock.request_count(), before);
}

#[tokio::test]
async fn bindings_follow_projects_and_try_every_installation() {
    let fx = fx().await;
    fx.host.add("p-a", PROJECT_A, REPO_A, 1001);
    fx.host.add("p-b", PROJECT_B, REPO_B, 2002);
    fx.host.add("p-c", "Third", "acme-private/not-visible", 0);
    fx.host
        .ids
        .lock()
        .unwrap()
        .remove("acme-private/not-visible");
    let app = fx.app(fast());
    fx.connect(&app, &[1001]).await;
    // Repo B lives in another installation of the tenant (linked by a colleague's seat).
    fx.mock.github_link(88);
    fx.mock.github_allow(88, &[2002]);

    assert!(!app.sync_bindings().await.unwrap());
    assert_eq!(fx.mock.github_bindings(), vec![(77, 1001), (88, 2002)]);
    let s = app.status().unwrap();
    let repos = s["repos"].as_array().unwrap();
    let by = |pid: &str| {
        repos
            .iter()
            .find(|r| r["project_id"] == pid)
            .unwrap()
            .clone()
    };
    assert_eq!(by("p-a")["bound"], true);
    assert_eq!(by("p-b")["bound"], true);
    assert_eq!(by("p-c")["bound"], false);
    assert!(by("p-c")["problem"].as_str().unwrap().contains("can't see"));

    // A repository outside every installation is refused with a plain reason.
    fx.host.add("p-d", "Fourth", "acme-private/outside", 4004);
    app.sync_bindings().await.unwrap();
    let s = app.status().unwrap();
    let d = s["repos"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["project_id"] == "p-d")
        .unwrap()
        .clone();
    assert_eq!(d["bound"], false);
    assert!(d["problem"]
        .as_str()
        .unwrap()
        .contains("isn't in the Tamma Desktop app"));

    // Removing a project unbinds its repository.
    fx.host.remove("p-b");
    app.sync_bindings().await.unwrap();
    assert_eq!(fx.mock.github_bindings(), vec![(77, 1001)]);

    // Two projects on the same repository: the repository stays bound until both are gone.
    fx.host.add("p-a2", "Alpha copy", REPO_A, 1001);
    app.sync_bindings().await.unwrap();
    fx.host.remove("p-a");
    app.sync_bindings().await.unwrap();
    assert_eq!(fx.mock.github_bindings(), vec![(77, 1001)]);
    fx.host.remove("p-a2");
    app.sync_bindings().await.unwrap();
    assert!(fx.mock.github_bindings().is_empty());
}

#[tokio::test]
async fn projects_added_later_are_bound_by_the_background_loop() {
    let fx = fx().await;
    // Requests are held as long as in production: a project change must not wait for them.
    let mut cfg = fast();
    cfg.long_wait_s = 50;
    let app = fx.app(cfg);
    fx.connect(&app, &[1001, 2002]).await;
    app.start();
    eventually("first sync", || {
        !app.status().unwrap()["last_sync_at_ms"].is_null()
    })
    .await;
    fx.host.add("p-b", PROJECT_B, REPO_B, 2002);
    let status = app.sync_now().unwrap();
    assert!(!status["last_sync_at_ms"].is_null());
    eventually("bound after add", || {
        fx.mock.github_bindings() == vec![(77, 2002)]
    })
    .await;
    fx.host.remove("p-b");
    app.projects_changed();
    eventually("unbound after remove", || {
        fx.mock.github_bindings().is_empty()
    })
    .await;
    app.shutdown(Duration::from_secs(2)).await;
}

#[tokio::test]
async fn events_are_routed_by_repo_acknowledged_and_the_cursor_survives_restarts() {
    let fx = fx().await;
    fx.host.add("p-a", PROJECT_A, REPO_A, 1001);
    fx.host.add("p-b", PROJECT_B, REPO_B, 2002);
    let app = fx.app(fast());
    fx.connect(&app, &[1001, 2002]).await;
    app.start();
    eventually("bound", || fx.mock.github_bindings().len() == 2).await;
    eventually("start-up reconcile", || fx.host.reconciles() >= 1).await;

    fx.mock.github_push(event("issues", "opened", 1001, 7));
    fx.mock
        .github_push(event("issue_comment", "created", 2002, 3));
    // An event for a repository no project uses is acknowledged but goes nowhere.
    fx.mock.github_push(event("issues", "opened", 9999, 1));
    let last = fx.mock.github_push(json!({
        "delivery_id": "d-sub", "installation_id": 77, "event": "sub_issues", "action": "sub_issue_added",
        "parent_repo_id": 1001, "parent_number": 1, "sub_repo_id": 2002, "sub_number": 2,
        "received_at_ms": 1_700_000_000_500u64,
    }));
    eventually("delivered", || fx.host.delivered().len() == 4).await;
    let d = fx.host.delivered();
    assert_eq!(d[0].0, "p-a");
    assert_eq!(d[0].1.event, "issues");
    assert_eq!(d[0].1.number, Some(7));
    assert_eq!(d[1].0, "p-b");
    assert_eq!(d[1].1.event, "issue_comment");
    // The sub-issue link names both repositories, so both projects hear about it.
    assert_eq!((d[2].0.as_str(), d[3].0.as_str()), ("p-a", "p-b"));
    eventually("acknowledged", || fx.mock.github_queue_len() == 0).await;
    let s = app.status().unwrap();
    assert_eq!(s["last_event_at_ms"], 1_700_000_000_500u64);
    app.shutdown(Duration::from_secs(3)).await;
    assert_eq!(
        fx.brain.store().gh_state(&fx.key()).unwrap().cursor,
        last.to_string()
    );

    // A new process starts from the stored cursor, acknowledging what was handled.
    let reconciles = fx.host.reconciles();
    let acks_before = fx.mock.github_acks().len();
    let app2 = fx.app(fast());
    app2.start();
    eventually("restart reconcile", || fx.host.reconciles() > reconciles).await;
    eventually("first poll after restart", || {
        fx.mock.github_acks().len() > acks_before
    })
    .await;
    assert_eq!(fx.mock.github_acks()[acks_before], last);
    assert_eq!(fx.host.delivered().len(), 4, "nothing was delivered twice");
    app2.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn a_gap_reconciles_from_github() {
    let fx = fx().await;
    fx.host.add("p-a", PROJECT_A, REPO_A, 1001);
    let app = fx.app(fast());
    fx.connect(&app, &[1001]).await;
    app.start();
    eventually("start-up reconcile", || fx.host.reconciles() == 1).await;
    fx.mock.github_push(event("issues", "opened", 1001, 1));
    fx.mock.github_drop_queue();
    eventually("gap reconcile", || fx.host.reconciles() == 2).await;
    assert_eq!(
        fx.host.reconciled.lock().unwrap()[1],
        vec!["p-a".to_owned()]
    );
    // The gap is acknowledged, so it is reconciled once.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fx.host.reconciles(), 2);
    app.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn installation_changes_update_the_repos_and_errors_back_off() {
    let fx = fx().await;
    fx.host.add("p-a", PROJECT_A, REPO_A, 1001);
    let app = fx.app(fast());
    fx.connect(&app, &[1001]).await;
    app.start();
    eventually("bound", || fx.mock.github_bindings().len() == 1).await;

    // The gateway is briefly unavailable: the loop retries and recovers.
    fx.mock.inject("/v2/events", 503, ErrorCode::Unavailable);
    fx.mock.inject("/v2/events", 503, ErrorCode::Unavailable);
    fx.mock.github_push(event("issues", "opened", 1001, 2));
    eventually("delivered after retries", || fx.host.delivered().len() == 1).await;

    let mut removed = event("installation_repositories", "removed", 0, 0);
    removed["repo_id"] = Value::Null;
    removed["number"] = Value::Null;
    removed["repos_removed"] = json!([1001]);
    fx.mock.github_push(removed);
    eventually("repo marked removed", || {
        app.status().unwrap()["repos"][0]["problem"]
            .as_str()
            .is_some_and(|p| p.contains("removed from the Tamma Desktop app"))
    })
    .await;

    let mut deleted = event("installation", "deleted", 0, 0);
    deleted["repo_id"] = Value::Null;
    deleted["number"] = Value::Null;
    fx.mock.github_push(deleted);
    eventually("uninstalled", || {
        app.status().unwrap()["connected"] == false
    })
    .await;
    let s = app.status().unwrap();
    assert!(s["problem"]
        .as_str()
        .unwrap()
        .contains("uninstalled on GitHub"));
    app.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn disconnect_unbinds_stops_polling_and_forgets_local_state() {
    let fx = fx().await;
    fx.host.add("p-a", PROJECT_A, REPO_A, 1001);
    let app = fx.app(fast());
    fx.connect(&app, &[1001]).await;
    app.start();
    eventually("bound", || fx.mock.github_bindings().len() == 1).await;
    fx.mock.github_push(event("issues", "opened", 1001, 1));
    eventually("delivered", || fx.host.delivered().len() == 1).await;

    let s = app.disconnect().await.unwrap();
    assert_eq!(s["connected"], false);
    assert_eq!(s["unbound"], 1);
    assert_eq!(s["repos"], json!([]));
    assert!(s["last_event_at_ms"].is_null());
    assert!(fx.mock.github_bindings().is_empty());
    assert_eq!(fx.brain.store().gh_state(&fx.key()).unwrap().cursor, "0");

    // No more polling.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let polls = fx.mock.github_acks().len();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(fx.mock.github_acks().len(), polls);
    app.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn a_borrowed_seat_refuses_disconnect_and_keeps_the_bindings() {
    let fx = fx_with(true).await;
    fx.host.add("p-a", PROJECT_A, REPO_A, 1001);
    let app = fx.app(fast());
    fx.connect(&app, &[1001]).await;
    assert!(!app.sync_bindings().await.unwrap());
    assert_eq!(fx.mock.github_bindings(), vec![(77, 1001)]);
    let before = fx.mock.request_count();

    let e = app.disconnect().await.unwrap_err();
    assert_eq!(e.stable_code(), tamma_brain_client::BORROWED_SEAT);
    assert_eq!(fx.mock.request_count(), before);
    assert_eq!(fx.mock.github_bindings(), vec![(77, 1001)]);
    assert_eq!(app.status().unwrap()["connected"], true);
}

#[tokio::test]
async fn only_ids_ever_reach_the_gateway() {
    let fx = fx().await;
    fx.host.add("p-a", PROJECT_A, REPO_A, 1001);
    fx.host.add("p-b", PROJECT_B, REPO_B, 2002);
    let app = fx.app(fast());
    app.start();
    let v = app.connect_start().await.unwrap();
    assert_eq!(v["status"], "waiting");
    let port = fx.mock.github_install_ports()[0].unwrap();
    let ticket = fx.mock.github_ticket(77, &[1001, 2002]);
    reqwest::get(format!(
        "http://127.0.0.1:{port}/github/linked?ticket={ticket}"
    ))
    .await
    .unwrap();
    eventually("bound", || fx.mock.github_bindings().len() == 2).await;
    fx.mock.github_push(event("issues", "opened", 1001, 1));
    eventually("delivered", || fx.host.delivered().len() == 1).await;
    fx.host.remove("p-b");
    app.projects_changed();
    eventually("unbound", || fx.mock.github_bindings().len() == 1).await;
    app.disconnect().await.unwrap();
    app.shutdown(Duration::from_secs(3)).await;

    let forbidden = [
        PROJECT_A, PROJECT_B, REPO_A, REPO_B, "p-a", "p-b", "alpha", "beta", "acme",
    ];
    for seen in fx.mock.seen() {
        if !seen.path.starts_with("/v2/") {
            continue;
        }
        for word in forbidden {
            assert!(
                !seen.path.to_lowercase().contains(&word.to_lowercase()),
                "{}",
                seen.path
            );
        }
        let query = seen.path.split_once('?').map(|(_, q)| q).unwrap_or("");
        for kv in query.split('&').filter(|kv| !kv.is_empty()) {
            let (k, v) = kv.split_once('=').unwrap();
            assert!(
                [
                    "port",
                    "cursor",
                    "wait",
                    "limit",
                    "installation_id",
                    "repo_id"
                ]
                .contains(&k),
                "{kv}"
            );
            assert!(v.bytes().all(|b| b.is_ascii_digit()), "{kv}");
        }
    }
    for body in fx.mock.request_bodies() {
        let obj = body.as_object().unwrap();
        for (k, v) in obj {
            match k.as_str() {
                "installation_id" | "repo_id" => assert!(v.is_u64(), "{body}"),
                "ticket" => assert!(v.as_str().unwrap().len() == 11, "{body}"),
                // Device registration (part of signing in) is not GitHub traffic.
                "device_id" | "public_key" | "label" => {}
                other => panic!("unexpected field `{other}` sent: {body}"),
            }
        }
    }
}

#[tokio::test]
async fn with_tamma_ai_off_nothing_is_sent_and_signing_out_forgets_github() {
    let fx = fx().await;
    fx.host.add("p-a", PROJECT_A, REPO_A, 1001);
    let app = fx.app(fast());
    fx.connect(&app, &[1001]).await;
    app.sync_bindings().await.unwrap();
    assert_eq!(fx.mock.github_bindings(), vec![(77, 1001)]);
    fx.brain
        .store()
        .gh_unchecked(&fx.key())
        .set_cursor("12")
        .unwrap();

    // Tamma AI switched off: a typed code and Disconnect stay on this computer.
    fx.brain
        .configure(ConfigureParams {
            tamma_ai_enabled: Some(false),
            brain_url: None,
            engine: None,
        })
        .unwrap();
    let before = fx.mock.request_count();
    let ticket = fx.mock.github_ticket(78, &[1001]);
    let v = app.connect_code(&ticket).await.unwrap();
    assert_eq!(v["status"], "failed");
    let s = app.disconnect().await.unwrap();
    assert_eq!(s["connected"], false);
    assert_eq!(s["unbound"], 0);
    assert_eq!(
        fx.mock.request_count(),
        before,
        "nothing reached the gateway"
    );

    // Signing out forgets what the previous seat connected, including its cursor.
    fx.brain
        .configure(ConfigureParams {
            tamma_ai_enabled: Some(true),
            brain_url: None,
            engine: None,
        })
        .unwrap();
    fx.connect(&app, &[1001]).await;
    fx.brain
        .store()
        .gh_unchecked(&fx.key())
        .set_cursor("40")
        .unwrap();
    fx.brain.logout().await.unwrap();
    assert!(!fx.brain.store().gh_any_state().unwrap());
}

fn seat_for(tid: Option<&str>, sub: &str) -> String {
    let mut claims =
        json!({"sub": sub, "seat_tier": "pro", "nonce": uuid::Uuid::new_v4().to_string()});
    if let Some(tid) = tid {
        claims["tid"] = json!(tid);
    }
    let claims = tamma_brain_client::device::b64e(claims.to_string().as_bytes());
    ["h.", claims.as_str(), ".s"].concat()
}

#[tokio::test]
async fn a_late_answer_after_a_reset_writes_nothing_and_the_held_request_stops() {
    let fx = fx().await;
    fx.host.add("p-a", PROJECT_A, REPO_A, 1001);
    // Held requests as long as in production.
    let mut cfg = fast();
    cfg.long_wait_s = 50;
    let app = fx.app(cfg);
    fx.connect(&app, &[1001]).await;

    // An answer that was in flight when the state was reset is dropped.
    let stale = app.attempt().unwrap();
    app.reset().unwrap();
    fx.connect(&app, &[1001]).await;
    let late = tamma_brain_client::github::EventsResponse {
        events: vec![serde_json::from_value(event("issues", "opened", 1001, 9)).unwrap()],
        cursor: "50".into(),
        gap: false,
    };
    assert!(app.handle_events(late, &stale).await.is_err());
    let st = fx.brain.store().gh_state(&fx.key()).unwrap();
    assert_eq!(st.cursor, "0");
    assert!(st.last_event_at_ms.is_none());
    assert!(fx.host.delivered().is_empty());

    // A held request is cancelled by the reset: an event queued just after it is not taken.
    app.start();
    eventually("bound", || fx.mock.github_bindings().len() == 1).await;
    // No events were requested before the loop started, so one ack means a request is held.
    eventually("request held", || !fx.mock.github_acks().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    fx.brain
        .configure(ConfigureParams {
            tamma_ai_enabled: Some(false),
            brain_url: None,
            engine: None,
        })
        .unwrap();
    fx.mock.github_push(event("issues", "opened", 1001, 10));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        fx.host.delivered().is_empty(),
        "the held request was dropped"
    );
    assert_eq!(fx.mock.github_queue_len(), 1, "nothing was acknowledged");
    let s = app.status().unwrap();
    assert_eq!(s["connected"], false);
    assert_eq!(s["updates"], "off");
    app.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn signing_in_as_another_seat_clears_github_state_and_the_same_seat_keeps_it() {
    let fx = fx().await;
    let set = |seat: String| {
        let brain = fx.brain.clone();
        async move {
            brain
                .set_session(serde_json::from_value(json!({"seat_jwt": seat})).unwrap())
                .await
                .unwrap();
        }
    };
    let store = fx.brain.store().clone();
    let plant = |key: &str| {
        let w = store.gh_unchecked(key);
        w.set_installation(Some(77), 1).unwrap();
        w.set_cursor("9").unwrap();
    };

    // Account A of tenant 1.
    set(seat_for(Some("t1"), "account-a")).await;
    let a = fx.key();
    plant(&a);
    // The same seat signing in again (a new value, same claims) keeps its state.
    set(seat_for(Some("t1"), "account-a")).await;
    assert_eq!(fx.key(), a);
    let st = store.gh_state(&a).unwrap();
    assert_eq!((st.installation_id, st.cursor.as_str()), (Some(77), "9"));

    // Same seat id in another tenant: a different seat, everything is forgotten.
    set(seat_for(Some("t2"), "account-a")).await;
    assert_ne!(fx.key(), a);
    assert!(!store.gh_any_state().unwrap());

    // Asymmetric claims (the new value names no tenant): a change, and no state at all.
    let t2 = fx.key();
    plant(&t2);
    set(seat_for(None, "account-a")).await;
    assert!(fx.brain.github_seat_key().is_none());
    assert!(!store.gh_any_state().unwrap());

    // Another account of the same tenant: forgotten too.
    set(seat_for(Some("t1"), "account-a")).await;
    plant(&fx.key());
    set(seat_for(Some("t1"), "account-b")).await;
    assert!(!store.gh_any_state().unwrap());

    // Pointing Tamma at another gateway forgets it too.
    plant(&fx.key());
    fx.brain
        .configure(ConfigureParams {
            tamma_ai_enabled: None,
            brain_url: Some("http://127.0.0.1:9".into()),
            engine: None,
        })
        .unwrap();
    assert!(!store.gh_any_state().unwrap());
}

#[tokio::test]
async fn a_mistyped_code_is_explained_while_the_browser_attempt_keeps_waiting() {
    let fx = fx().await;
    let app = fx.app(fast());
    let v = app.connect_start().await.unwrap();
    assert_eq!(v["status"], "waiting");
    let v = app.connect_code("ABCDE-FGHJU").await.unwrap();
    assert_eq!(v["status"], "waiting");
    assert!(v["message"]
        .as_str()
        .unwrap()
        .contains("ten letters and numbers"));
    // The status answer shows it too, not an unchanged "waiting".
    let s = app.status().unwrap();
    assert!(s["connect"]["message"]
        .as_str()
        .unwrap()
        .contains("ten letters"));
    // A code the gateway doesn't know: still waiting, with the reason.
    let v = app.connect_code("ZZZZZ-99999").await.unwrap();
    assert_eq!(v["status"], "waiting");
    assert!(v["message"]
        .as_str()
        .unwrap()
        .contains("expired or was already used"));
    // A stray ticket on the loopback port doesn't end the attempt either.
    let port = fx.mock.github_install_ports()[0].unwrap();
    let page = reqwest::get(format!(
        "http://127.0.0.1:{port}/github/linked?ticket=YYYYY-88888"
    ))
    .await
    .unwrap();
    assert_eq!(page.status(), 403);
    assert_eq!(app.status().unwrap()["connect"]["status"], "waiting");
    // The right one connects (typing O for 0 is fine, as on the gateway).
    let ticket = fx.mock.github_ticket(77, &[]);
    let v = app.connect_code(&ticket.replace('0', "o")).await.unwrap();
    assert_eq!(v["status"], "connected", "{v}");
}

/// Review of #580 (round 4): a command already running when the connect listener opens may
/// connect and say nothing. The listener reads each connection in turn (up to 5 s), so one idle
/// connection holds the browser's real ticket back, and a new one every few seconds keeps it
/// back for the whole attempt.
#[tokio::test]
async fn rev580r4_an_idle_connection_does_not_hold_up_the_real_ticket() {
    let fx = fx().await;
    let app = fx.app(fast());
    app.connect_start().await.unwrap();
    let port = fx.mock.github_install_ports()[0].unwrap();
    let idle = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let ticket = fx.mock.github_ticket(77, &[]);
    let answered = tokio::time::timeout(
        Duration::from_secs(2),
        reqwest::get(format!(
            "http://127.0.0.1:{port}/github/linked?ticket={ticket}"
        )),
    )
    .await;
    drop(idle);
    let page = answered
        .expect("the real ticket waited more than 2 s behind one idle connection")
        .unwrap();
    assert_eq!(page.status(), 200);
}

/// Past the listener's limit of connections read at once the oldest is dropped, so a flood of
/// idle ones still can't keep the browser's ticket out.
#[tokio::test]
async fn a_flood_of_idle_connections_does_not_keep_the_real_ticket_out() {
    let fx = fx().await;
    let app = fx.app(fast());
    app.connect_start().await.unwrap();
    let port = fx.mock.github_install_ports()[0].unwrap();
    let mut idle = Vec::new();
    for _ in 0..100 {
        idle.push(
            tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap(),
        );
    }
    let ticket = fx.mock.github_ticket(77, &[]);
    let page = tokio::time::timeout(
        Duration::from_secs(3),
        reqwest::get(format!(
            "http://127.0.0.1:{port}/github/linked?ticket={ticket}"
        )),
    )
    .await
    .expect("the real ticket waited behind idle connections")
    .unwrap();
    drop(idle);
    assert_eq!(page.status(), 200);
}

/// Review of #580 (round 6): 64 connections that each sent a byte and stalled (free for anything
/// on this computer) fill the listener's readers, and then the oldest reader *that has sent
/// nothing* goes whenever another connection arrives. The browser's connection is silent for the
/// moment between connecting and sending, so it is the one that goes.
#[tokio::test]
async fn rev580r6_slow_connections_do_not_close_the_browsers_before_it_sends() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let fx = fx().await;
    let app = fx.app(fast());
    app.connect_start().await.unwrap();
    let port = fx.mock.github_install_ports()[0].unwrap();
    let mut slow = Vec::new();
    for _ in 0..64 {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        s.write_all(b"G").await.unwrap();
        slow.push(s);
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut real = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Any other connection arriving before the browser's request does.
    let _other = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let _ = real
        .write_all(b"GET /github/linked HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .await;
    let mut answer = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), real.read_to_end(&mut answer)).await;
    assert!(
        answer.starts_with(b"HTTP/1.1 404"),
        "the browser's connection was closed unanswered ({} bytes back)",
        answer.len()
    );
    drop(slow);
}

/// Review of #580 (round 6): a reader that has not been polled yet has not "spoken", although the
/// request is already in its socket. When connections arrive faster than the readers get to run
/// (here the runtime has one thread, as on a one-core computer or a busy one), the 65th accept
/// aborts the oldest "silent" reader, which is the browser's, whose whole request is waiting.
#[tokio::test]
async fn rev580r6_a_reader_that_has_not_run_yet_is_not_dropped_as_silent() {
    use std::io::{Read, Write};
    let fx = fx().await;
    let app = fx.app(fast());
    app.connect_start().await.unwrap();
    let port = fx.mock.github_install_ports()[0].unwrap();
    // Blocking connects: the listener's task does not run until this test next awaits.
    let mut real = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    real.write_all(b"GET /github/linked HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .unwrap();
    let silent: Vec<_> = (0..100)
        .map(|_| std::net::TcpStream::connect(("127.0.0.1", port)).unwrap())
        .collect();
    let answer = tokio::task::spawn_blocking(move || {
        real.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut answer = Vec::new();
        let _ = real.read_to_end(&mut answer);
        (answer, silent)
    })
    .await
    .unwrap()
    .0;
    assert!(
        answer.starts_with(b"HTTP/1.1 404"),
        "the browser's whole request was dropped unanswered ({} bytes back)",
        answer.len()
    );
}

/// The round-5 flood test above ends its flood before its requests start and passes on round 4's
/// code. The case it was written for: a request that has begun (here sent in two parts, as a slow
/// client does) when 100 connections arrive. Past the limit the oldest reader goes: round 4's
/// went whatever it was doing, so the browser's was cut off mid-request.
#[tokio::test]
async fn rev580r6_a_request_that_has_begun_survives_a_flood_of_silent_connections() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let fx = fx().await;
    let app = fx.app(fast());
    app.connect_start().await.unwrap();
    let port = fx.mock.github_install_ports()[0].unwrap();
    let mut real = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    real.write_all(b"GET /github/linked HTTP/1.1\r\nHost: 127.0.0.1\r\n")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut silent = Vec::new();
    for _ in 0..100 {
        silent.push(
            tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap(),
        );
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let _ = real.write_all(b"\r\n").await;
    let mut answer = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), real.read_to_end(&mut answer)).await;
    drop(silent);
    assert!(
        answer.starts_with(b"HTTP/1.1 404"),
        "a request that had begun was cut off by a flood of silent connections ({} bytes back)",
        answer.len()
    );
}

/// Review of #580 (round 6), against a mutant (deleting the reaping of finished readers passes
/// every other test; this passes on the real code): readers that are done and answered do not
/// count toward the limit. A request that has begun, then 300 others (more than the limit of
/// 256) that each finish, then the rest of the first.
#[tokio::test]
async fn rev580r6_readers_that_are_done_do_not_count_against_the_limit() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let fx = fx().await;
    let app = fx.app(fast());
    app.connect_start().await.unwrap();
    let port = fx.mock.github_install_ports()[0].unwrap();
    let mut slow = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    slow.write_all(b"GET /github/linked HTTP/1.1\r\nHost: 127.0.0.1\r\n")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    for _ in 0..300 {
        let mut done = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        done.write_all(b"GET /x HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .unwrap();
        let mut answer = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(3), done.read_to_end(&mut answer)).await;
        assert!(answer.starts_with(b"HTTP/1.1 404"));
    }
    let _ = slow.write_all(b"\r\n").await;
    let mut answer = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), slow.read_to_end(&mut answer)).await;
    assert!(
        answer.starts_with(b"HTTP/1.1 404"),
        "a request that had begun was cut off by 300 that had finished ({} bytes back)",
        answer.len()
    );
}

/// Review of #580 (round 4): anything on this computer can send a well-shaped ticket to the
/// listener. When the gateway can't confirm it (here 503), the browser's real attempt is not
/// ended: the made-up ticket gets 502 and a reason, and the real one still connects.
#[tokio::test]
async fn an_error_confirming_a_made_up_ticket_does_not_end_the_attempt() {
    let fx = fx().await;
    let app = fx.app(fast());
    app.connect_start().await.unwrap();
    let port = fx.mock.github_install_ports()[0].unwrap();
    fx.mock
        .inject("/v2/github/installations", 503, ErrorCode::Unavailable);
    let forged = reqwest::get(format!(
        "http://127.0.0.1:{port}/github/linked?ticket=YYYYY-88888"
    ))
    .await
    .unwrap();
    assert_eq!(forged.status(), 502);
    let s = app.status().unwrap();
    assert_eq!(s["connect"]["status"], "waiting", "{s}");
    assert!(s["connect"]["message"].is_string(), "{s}");
    let ticket = fx.mock.github_ticket(77, &[]);
    let page = reqwest::get(format!(
        "http://127.0.0.1:{port}/github/linked?ticket={ticket}"
    ))
    .await
    .unwrap();
    assert_eq!(page.status(), 200);
    assert_eq!(app.status().unwrap()["connect"]["status"], "connected");
}

/// Every events request so far that carried `cursor`.
fn polls_with_cursor(mock: &MockBrain, cursor: u64) -> usize {
    mock.seen()
        .iter()
        .filter(|s| {
            s.path.starts_with("/v2/events?") && s.path.contains(&format!("cursor={cursor}&"))
        })
        .count()
}

#[tokio::test]
async fn a_reset_during_reconcile_sends_no_poll_with_the_old_cursor() {
    let fx = fx().await;
    fx.host.add("p-a", PROJECT_A, REPO_A, 1001);
    let app = fx.app(fast());
    fx.connect(&app, &[1001]).await;
    app.sync_bindings().await.unwrap();
    fx.brain
        .store()
        .gh_unchecked(&fx.key())
        .set_cursor("7")
        .unwrap();
    *fx.host.slow_reconcile.lock().unwrap() = Duration::from_millis(400);
    app.start();
    eventually("reconcile started", || fx.host.reconciles() >= 1).await;
    app.reset().unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(polls_with_cursor(&fx.mock, 7), 0);
    assert!(!fx.brain.store().gh_any_state().unwrap());
    app.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn a_reset_during_a_binding_sync_sends_nothing_more() {
    let fx = fx().await;
    fx.host.add("p-a", PROJECT_A, REPO_A, 1001);
    let app = fx.app(fast());
    fx.connect(&app, &[1001]).await;
    fx.brain
        .store()
        .gh_unchecked(&fx.key())
        .set_cursor("7")
        .unwrap();
    *fx.host.slow_projects.lock().unwrap() = Duration::from_millis(400);
    app.start();
    eventually("sync started", || {
        *fx.host.project_lookups.lock().unwrap() >= 1
    })
    .await;
    let before = fx.mock.request_count();
    app.reset().unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    // No bind and no poll after the reset; nothing stored.
    assert_eq!(fx.mock.request_count(), before);
    assert!(fx.mock.github_bindings().is_empty());
    assert_eq!(polls_with_cursor(&fx.mock, 7), 0);
    assert!(!fx.brain.store().gh_any_state().unwrap());
    app.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn a_reset_while_asking_for_the_install_link_keeps_nothing() {
    let fx = fx().await;
    let app = fx.app(fast());
    fx.mock.github_delay("/v2/github/install", 400);
    let starting = {
        let app = app.clone();
        tokio::spawn(async move { app.connect_start().await })
    };
    tokio::time::sleep(Duration::from_millis(150)).await;
    app.reset().unwrap();
    let v = starting.await.unwrap().unwrap();
    assert_eq!(v["status"], "failed", "{v}");
    let s = app.status().unwrap();
    // Nothing recorded: no stale "failed" view, no dead "waiting" entry blocking Connect.
    assert!(s["connect"].is_null(), "{s}");
    // Connect works again right away.
    fx.mock.github_delay("/v2/github/install", 0);
    assert_eq!(app.connect_start().await.unwrap()["status"], "waiting");
    assert!(!fx.brain.store().gh_any_state().unwrap());
}

#[tokio::test]
async fn a_reset_while_the_browser_is_sending_the_ticket_confirms_nothing() {
    use tokio::io::AsyncWriteExt as _;
    let fx = fx().await;
    let app = fx.app(fast());
    let v = app.connect_start().await.unwrap();
    assert_eq!(v["status"], "waiting");
    let port = fx.mock.github_install_ports()[0].unwrap();
    let ticket = fx.mock.github_ticket(77, &[]);
    // The browser has started sending its request when the reset happens.
    let mut conn = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    conn.write_all(b"GET /github/linked?ticket=").await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    app.reset().unwrap();
    let _ = conn
        .write_all(format!("{ticket} HTTP/1.1\r\nhost: x\r\n\r\n").as_bytes())
        .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        !fx.mock
            .seen()
            .iter()
            .any(|s| s.path == "/v2/github/installations" && s.method == "POST"),
        "the ticket was not confirmed"
    );
    assert_eq!(app.status().unwrap()["connected"], false);
    assert!(!fx.brain.store().gh_any_state().unwrap());
}

#[tokio::test]
async fn a_refresh_into_another_seat_mid_poll_never_resends_the_old_cursor() {
    use tamma_brain_client::mock::SeatLedger;
    use tamma_brain_client::mock_auth::{MockAuthOptions, MockAuthServer};
    let ledger = SeatLedger::default();
    let mock = MockBrain::start_with_ledger(ledger.clone(), "unused-marker")
        .await
        .unwrap();
    let auth = MockAuthServer::start(
        ledger.clone(),
        MockAuthOptions {
            subject: Some("seat-1".into()),
            tenant: Some("tenant-1".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = BrainConfig::new(dir.path().join("brain"));
    cfg.auth_url_override = Some(auth.url());
    cfg.login_poll_unit = Duration::from_millis(10);
    let brain = Arc::new(BrainService::open(cfg, Arc::new(NoExec)).unwrap());
    brain.accept_workflow_consent().unwrap();
    brain
        .configure(ConfigureParams {
            tamma_ai_enabled: Some(true),
            brain_url: Some(mock.url()),
            engine: None,
        })
        .unwrap();
    let login = brain
        .login_start(tamma_brain_client::LoginStartParams { label: None })
        .await
        .unwrap();
    let login_id = login["login_id"].as_str().unwrap().to_owned();
    for _ in 0..100 {
        if auth.approve_latest() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    for _ in 0..500 {
        let v = brain
            .login_status(tamma_brain_client::LoginIdParams {
                login_id: Some(login_id.clone()),
            })
            .unwrap();
        if v["status"] == "completed" && brain.status().unwrap()["device_registered"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(brain.status().unwrap()["device_registered"], true);
    let key = brain.github_seat_key().expect("tid and sub");

    let host = Arc::new(FakeHost::default());
    let app = GithubApp::new(brain.clone(), host.clone(), fast());
    let ticket = mock.github_ticket(77, &[]);
    assert_eq!(
        app.connect_code(&ticket).await.unwrap()["status"],
        "connected"
    );
    brain.store().gh_unchecked(&key).set_cursor("7").unwrap();

    // The portal now answers refreshes with another seat, and the gateway stops taking the
    // current one: the next events request is refused and refreshed into seat-2.
    auth.set_identity(Some("seat-2"), Some("tenant-1"));
    for seat in auth.minted_seats() {
        ledger.revoke(&seat);
    }
    app.start();
    eventually("reset by the seat change", || {
        !brain.store().gh_any_state().unwrap()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let with_old_cursor: Vec<_> = mock
        .seen()
        .into_iter()
        .filter(|s| s.path.starts_with("/v2/events?") && s.path.contains("cursor=7&"))
        .collect();
    assert!(!with_old_cursor.is_empty(), "the old seat asked once");
    assert!(
        with_old_cursor.iter().all(|s| s.status == 401),
        "the old cursor was never sent as the new seat: {with_old_cursor:?}"
    );
    assert_ne!(brain.github_seat_key().as_deref(), Some(key.as_str()));
    app.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn a_disconnect_racing_a_seat_switch_keeps_the_new_seats_state() {
    let fx = fx().await;
    fx.host.add("p-a", PROJECT_A, REPO_A, 1001);
    let app = fx.app(fast());
    fx.connect(&app, &[1001]).await;
    app.sync_bindings().await.unwrap();
    assert_eq!(fx.mock.github_bindings().len(), 1);
    // Unbinding seat A's repository is slow; seat B signs in meanwhile.
    fx.mock.github_delay("/v2/github/bindings", 400);
    let disconnecting = {
        let app = app.clone();
        tokio::spawn(async move { app.disconnect().await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    fx.brain
        .set_session(
            serde_json::from_value(json!({"seat_jwt": seat_for(Some("tenant-1"), "seat-b")}))
                .unwrap(),
        )
        .await
        .unwrap();
    let b = fx.key();
    let w = fx.brain.store().gh_unchecked(&b);
    w.set_installation(Some(88), 1).unwrap();
    w.set_cursor("4").unwrap();
    disconnecting.await.unwrap().unwrap();
    let st = fx.brain.store().gh_state(&b).unwrap();
    assert_eq!(st.installation_id, Some(88), "seat B's connection survives");
    assert_eq!(st.cursor, "4");
}

#[path = "unit/github_recovery.rs"]
mod recovery;

/// Makes every log call site interesting for good, process-wide, so a test's own logger sees its
/// events however other tests' threads met the call site first. It drops what it is sent.
fn every_call_site_logs() {
    struct Accepting;
    impl tracing::Subscriber for Accepting {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, _: &tracing::Event<'_>) {}
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = tracing::subscriber::set_global_default(Accepting);
        tracing::callsite::rebuild_interest_cache();
    });
}

/// The `refused` counts of the log lines written while it is the default logger.
#[derive(Clone, Default)]
struct RefusedLines(Arc<Mutex<Vec<u64>>>);

impl tracing::Subscriber for RefusedLines {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Count(Option<u64>);
        impl tracing::field::Visit for Count {
            fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
                if field.name() == "refused" {
                    self.0 = Some(value);
                }
            }
            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
        }
        let mut count = Count(None);
        event.record(&mut count);
        if let Some(n) = count.0 {
            self.0.lock().unwrap().push(n);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// Review of #580 (round 6): the connect listener's refusals are one line at once and then one
/// line per interval, and the count not yet logged is written when the attempt ends. Six
/// requests without a ticket: a line for the first (1) and one at the end (5).
#[tokio::test]
async fn refusals_are_one_line_at_once_and_a_last_line_when_the_attempt_ends() {
    every_call_site_logs();
    let lines = RefusedLines::default();
    let _logger = tracing::subscriber::set_default(lines.clone());
    let fx = fx().await;
    let app = fx.app(fast());
    app.connect_start().await.unwrap();
    let port = fx.mock.github_install_ports()[0].unwrap();
    for _ in 0..6 {
        let page = reqwest::get(format!("http://127.0.0.1:{port}/favicon.ico"))
            .await
            .unwrap();
        assert_eq!(page.status(), 404);
    }
    assert_eq!(*lines.0.lock().unwrap(), vec![1]);
    app.connect_cancel().unwrap();
    let started = std::time::Instant::now();
    while lines.0.lock().unwrap().len() < 2 && started.elapsed() < Duration::from_secs(5) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(*lines.0.lock().unwrap(), vec![1, 5]);
}
