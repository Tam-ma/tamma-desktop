//! Live measurement (#1111): what one Orchestrator turn costs with and without a project's saved
//! status checks. A real `tammad` (the build under test, by path) and one real Claude account.
//!
//! It spends real usage, so it runs only when asked. Without these variables it prints why and
//! passes:
//! - `TAMMA_E2E_ORC_PROMPT=1`
//! - `TAMMA_E2E_TAMMAD=<path to tammad>`: the build under test (before or after the change)
//! - `TAMMA_E2E_ACCOUNT=<a signed-in Claude config folder>`
//! - `TAMMA_E2E_MODEL=<model id>`: the one model every turn uses
//! - `TAMMA_E2E_WORKDIR=<folder>`: where each cell's Tamma home and repository go
//!
//! Optional: `TAMMA_E2E_CHECKS` (default 1000), `TAMMA_E2E_LABEL` (default `run`).
//!
//! For each seed (no status checks, then `TAMMA_E2E_CHECKS` of them) it starts its own daemon on
//! a fresh home and repository, adds the project, and for the second seed makes one real
//! Overview check (`workflow.status_answer`) and copies its run and events in the database. It
//! then sends one chat message and reports the turn's tokens (input, cache write, cache read,
//! output) from its `COST.TURN.RECORDED` records, and the wall time of `orc.chat`. It prints
//! sizes and counts only, never a prompt or a reply. Nothing is read from the account's folder
//! (`claude auth status` checks the sign-in and costs no tokens), and no session is resumed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::Instant;

use serde_json::{json, Value};
use tamma_core::process::Cmd;
use tamma_core::{StateRoot, UserSessionAuth};
use tammad::Client;

/// A message that needs no tool and a one-word reply, so the turn's cost is its prompt.
const MESSAGE: &str = "Reply with the single word OK and nothing else.";

struct Env {
    tammad: PathBuf,
    account: PathBuf,
    model: String,
    workdir: PathBuf,
    checks: usize,
    label: String,
}

impl Env {
    fn from_env() -> Result<Env, String> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        if var("TAMMA_E2E_ORC_PROMPT").as_deref() != Some("1") {
            return Err("set TAMMA_E2E_ORC_PROMPT=1 to spend real usage on it".into());
        }
        let path = |k: &str| var(k).map(PathBuf::from).ok_or(format!("{k} is not set"));
        let env = Env {
            tammad: path("TAMMA_E2E_TAMMAD")?,
            account: path("TAMMA_E2E_ACCOUNT")?,
            model: var("TAMMA_E2E_MODEL").ok_or("TAMMA_E2E_MODEL is not set")?,
            workdir: path("TAMMA_E2E_WORKDIR")?,
            checks: var("TAMMA_E2E_CHECKS").map_or(Ok(1000), |n| {
                n.parse().map_err(|e| format!("TAMMA_E2E_CHECKS: {e}"))
            })?,
            label: var("TAMMA_E2E_LABEL").unwrap_or_else(|| "run".into()),
        };
        let status = Cmd::new("claude")
            .args(["auth", "status"])
            .env("CLAUDE_CONFIG_DIR", &env.account)
            .output()
            .map_err(|e| format!("claude does not run: {e}"))?;
        let signed_in =
            serde_json::from_slice::<Value>(&status.stdout).is_ok_and(|v| v["loggedIn"] == true);
        if !signed_in {
            return Err("the folder TAMMA_E2E_ACCOUNT names is not signed in".into());
        }
        Ok(env)
    }
}

fn main() {
    if answered_a_list_request("live_orc_prompt_turn") {
        return;
    }
    let env = match Env::from_env() {
        Ok(env) => env,
        Err(reason) => {
            println!("live_orc_prompt_turn: skipped ({reason})");
            return;
        }
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    for checks in [0, env.checks] {
        let report = runtime.block_on(cell(&env, checks));
        println!("live_orc_prompt_turn: {report}");
    }
}

async fn cell(env: &Env, checks: usize) -> Value {
    let dir = env.workdir.join(format!("{}-{checks}", env.label));
    assert!(
        !dir.exists(),
        "the cell's folder under TAMMA_E2E_WORKDIR already exists"
    );
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "# measured\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let daemon = Daemon::start(&env.tammad, &dir.join("tamma"));
    let mut c = daemon.client().await;
    call(&mut c, "governance.dial.set", json!({"value": 100})).await;
    call(
        &mut c,
        "provider.account.register",
        json!({"instance_id": "live", "driver": "claude", "display_name": "Live",
               "account_home": {"custom": env.account}, "models": [env.model]}),
    )
    .await;
    call(
        &mut c,
        "provider.routing.chain.set",
        json!({"chain": {"id": "live-orchestrator", "scope": {"role": "orchestrator"},
                         "entries": [{"instance_id": "live", "model": env.model}]}}),
    )
    .await;
    let project = call(&mut c, "project.add", json!({"path": repo})).await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut seeded = json!(null);
    if checks > 0 {
        let check = call(
            &mut c,
            "workflow.status_answer",
            json!({"project_id": project}),
        )
        .await;
        let id = check["workflow_id"].as_str().unwrap().to_owned();
        seeded = copy_check(&dir.join("tamma/workflows/workflows.sqlite"), &id, checks);
    }
    let started = Instant::now();
    let reply = call(
        &mut c,
        "orc.chat",
        json!({"project_id": project, "text": MESSAGE}),
    )
    .await;
    let wall_ms = started.elapsed().as_millis();
    let events = all_events(&mut c).await;
    let turns: Vec<Value> = events
        .iter()
        .filter(|e| e["type"] == "COST.TURN.RECORDED")
        .map(|e| &e["payload"])
        .filter(|p| {
            p["agent_id"]
                .as_str()
                .is_some_and(|a| a.starts_with("orc-"))
        })
        .map(|p| {
            json!({"model": p["model"], "input": p["tokens"]["input"],
                   "cache_write": p["tokens"]["cache_write"],
                   "cache_read": p["tokens"]["cache_read"],
                   "output": p["tokens"]["output"], "duration_ms": p["duration_ms"]})
        })
        .collect();
    let sized: Vec<Value> = events
        .iter()
        .filter(|e| e["type"] == "ORC.PROMPT.SIZED")
        .map(|e| e["payload"]["sections"].clone())
        .collect();
    json!({
        "label": env.label, "status_checks": checks, "seeded": seeded,
        "orc_chat_wall_ms": wall_ms,
        "reply_chars": reply["reply"].as_str().map(|r| r.chars().count()),
        "turns": turns, "prompt_sections": sized,
    })
}

/// Copies Overview check `id` (its run and every event tagged with it) until the project holds
/// `n`, and says how big the real check's stored output was.
fn copy_check(db: &Path, id: &str, n: usize) -> Value {
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.busy_timeout(std::time::Duration::from_secs(30))
        .unwrap();
    let (outputs, params): (i64, i64) = conn
        .query_row(
            "SELECT length(outputs), length(params) FROM workflows WHERE workflow_id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let events: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM outbox o WHERE EXISTS (SELECT 1 FROM json_each(o.tags) t
               WHERE json_extract(t.value, '$[0]') = 'workflowId' AND json_extract(t.value, '$[1]') = ?1)",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    let copies = i64::try_from(n - 1).unwrap();
    conn.execute(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2)
         INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id,
            project_id, correlation_id, status, stage_index, generation, dry_run, params,
            graph, accepted, outputs, escalation, occurrence_id, created_at, updated_at)
         SELECT w.workflow_id || '-' || n.i, definition_id, definition_version,
            issue_id || '-' || n.i, project_id, correlation_id, status, stage_index,
            generation, dry_run, params, graph, accepted, outputs, escalation,
            occurrence_id, created_at, updated_at
         FROM workflows w, n WHERE w.workflow_id = ?1",
        rusqlite::params![id, copies],
    )
    .unwrap();
    conn.execute(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2)
         INSERT INTO outbox (event_key, event_type, payload, tags, created_at, delivered_at)
         SELECT o.event_key || '-' || n.i, o.event_type,
            REPLACE(o.payload, ?1, ?1 || '-' || n.i), REPLACE(o.tags, ?1, ?1 || '-' || n.i),
            o.created_at, o.delivered_at
         FROM outbox o, n
         WHERE EXISTS (SELECT 1 FROM json_each(o.tags) t
                       WHERE json_extract(t.value, '$[0]') = 'workflowId'
                         AND json_extract(t.value, '$[1]') = ?1)",
        rusqlite::params![id, copies],
    )
    .unwrap();
    json!({"check_outputs_bytes": outputs, "check_params_bytes": params,
           "check_events": events, "copies": copies})
}

struct Daemon {
    tammad: PathBuf,
    home: PathBuf,
    child: Child,
    secret: String,
}

fn random_hex(n: usize) -> String {
    let mut bytes = vec![0u8; n];
    std::fs::File::open("/dev/urandom")
        .unwrap()
        .read_exact(&mut bytes)
        .unwrap();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Daemon {
    fn start(tammad: &Path, home: &Path) -> Daemon {
        let secret = random_hex(24);
        StateRoot::open(home).unwrap();
        tamma_workflows::tutorial::testing::seed_finished(&home.join("workflows")).unwrap();
        let log = std::fs::File::create(home.with_extension("daemon.log")).unwrap();
        let mut child = Cmd::new(tammad)
            .args(["run", "--user-session-stdin", "--home"])
            .arg(home)
            .env_remove("TAMMA_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(log)
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "{secret}").unwrap();
        drop(stdin);
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let status: Value = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("bad daemon status line {line:?}: {e}"));
        assert_eq!(status["status"], "ready", "{status}");
        Daemon {
            tammad: tammad.to_owned(),
            home: home.to_owned(),
            child,
            secret,
        }
    }

    async fn client(&self) -> Client {
        let endpoint = StateRoot::open(&self.home).unwrap().socket_path();
        Client::connect_with_user_session(
            &endpoint,
            "tamma-desktop",
            UserSessionAuth::Capability {
                secret: self.secret.clone(),
            },
        )
        .await
        .unwrap()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = Cmd::new(&self.tammad)
            .args(["stop", "--home"])
            .arg(&self.home)
            .status();
        for _ in 0..100 {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let _ = self.child.kill();
    }
}

async fn call(c: &mut Client, method: &str, params: Value) -> Value {
    c.call(method, params)
        .await
        .unwrap_or_else(|e| panic!("{method} failed: {e}"))
}

async fn all_events(c: &mut Client) -> Vec<Value> {
    let mut out = Vec::new();
    let mut after = json!("0");
    loop {
        let page = call(
            c,
            "events.replay",
            json!({"after_seq": after, "limit": 128}),
        )
        .await;
        out.extend(page["events"].as_array().unwrap().iter().cloned());
        if page["has_more"] != json!(true) {
            return out;
        }
        after = page["next_after_seq"].clone();
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Cmd::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=live",
            "-c",
            "user.email=live@example.invalid",
        ])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?} failed");
}

/// cargo-nextest asks a test binary for its tests with `--list` before running them, then runs
/// each by name. This binary holds one test, so it answers the way libtest would and runs the
/// test only when not listing (a list request that ran the test would print free text, which
/// nextest refuses).
fn answered_a_list_request(name: &str) -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.iter().any(|a| a == "--list") {
        return false;
    }
    if !args.iter().any(|a| a == "--ignored") {
        println!("{name}: test");
    }
    true
}
