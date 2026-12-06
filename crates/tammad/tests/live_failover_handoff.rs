//! Live failover e2e (#525): a real `tammad` and real Claude Code accounts. When account A runs
//! out of usage, account B takes the same thread over, in the same worktree, knowing what came
//! before.
//!
//! It spends real usage, so it runs only when asked. Without these variables it prints why and
//! passes:
//! - `TAMMA_E2E_FAILOVER=1`
//! - `TAMMA_E2E_TAMMAD=<path to tammad>`, the build under test
//! - `TAMMA_E2E_ACCOUNT_A=<a signed-in Claude config folder>`, e.g. `~/.claude-a`
//! - account B, one or more of: `TAMMA_E2E_ACCOUNT_B=<a second signed-in Claude config folder>`;
//!   `TAMMA_E2E_OPENCODE_BIN=<opencode>` with `TAMMA_E2E_OPENCODE_MODEL`;
//!   `TAMMA_E2E_CODEX_BIN=<codex>` with `TAMMA_E2E_CODEX_MODEL` (and `TAMMA_E2E_CODEX_HOME`,
//!   default `~/.codex`). S1 and S3 use the first of these; S4 runs once per B.
//!
//! Optional:
//! - `TAMMA_E2E_CLAUDE_BIN` (default `claude`)
//! - `TAMMA_E2E_MODEL` (default `haiku`)
//! - `TAMMA_E2E_SCENARIOS` (default `S1,S3,S4`)
//! - `TAMMA_E2E_EXPECT=v0.1.44`: S3 asserts the known gap (the turn stops and waits for a
//!   person) instead of the fix
//! - `TAMMA_E2E_WORKDIR` (default the system temp folder)
//!
//! How "out of usage" is forced: account A's program is a small wrapper around the real
//! `claude`. It passes every call through until the test drops a trip file. Then its next turn
//! answers with Claude's own limit notice, either before starting (`start`) or after the
//! first tool has run (`mid`, in which case the real CLI is stopped). Account B's wrapper only
//! copies what Tamma sends it to a log, so the test sees exactly what B was told without
//! reading any transcript.
//!
//! Each scenario gets its own daemon and Tamma folder. Nothing is read from any account's
//! `projects/` folder. The real CLIs still write their own session files in the account
//! folders, as any use of those accounts does.
//!
//! - S1: a thread turn on A, then A is out at the start of the next turn. B finishes it with
//!   the thread's earlier turn handed over in full.
//! - S3: A is cut off after a tool ran. With the fix, B continues the same task in the same
//!   worktree and is told what A did. On v0.1.44 the turn stops and waits for a person.
//! - S4: S1 with B on the same provider (no `--resume` of A's session), and with B on OpenCode
//!   when it is set up.
// The rig wraps each provider in a /bin/sh script, so this e2e is Unix-only.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use serde_json::{json, Value};
use tamma_core::{StateRoot, UserSessionAuth};
use tammad::Client;

fn main() {
    let env = match Env::from_env() {
        Ok(env) => env,
        Err(reason) => {
            println!("live_failover_handoff: skipped ({reason})");
            return;
        }
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let mut failed = false;
    for scenario in env.scenarios.clone() {
        let legs: Vec<B> = match scenario.as_str() {
            "S1" | "S3" => env.bs.iter().take(1).cloned().collect(),
            "S4" => env.bs.clone(),
            other => panic!("unknown scenario {other}"),
        };
        for b in legs {
            let report = runtime.block_on(run(&env, &scenario, &b));
            println!(
                "live_failover_handoff: {}",
                serde_json::to_string_pretty(&report).unwrap()
            );
            failed |= report["failed_checks"]
                .as_array()
                .is_some_and(|f| !f.is_empty());
        }
    }
    assert!(
        !failed,
        "live_failover_handoff: some checks failed (see the reports above)"
    );
}

#[derive(Clone)]
struct B {
    driver: &'static str,
    /// The real program the wrapper runs.
    bin: PathBuf,
    /// The signed-in account folder (Claude config, `CODEX_HOME`); OpenCode has none.
    home: Option<PathBuf>,
    model: String,
}

impl B {
    /// The account id the scenario registers B under.
    fn instance_id(&self) -> &'static str {
        match self.driver {
            "claude" => "e2e-b",
            "codex" => "e2e-cx",
            _ => "e2e-oc",
        }
    }
}

struct Env {
    tammad: PathBuf,
    tammad_version: String,
    claude: PathBuf,
    python: PathBuf,
    account_a: PathBuf,
    /// Account B choices, in the order the scenarios use them.
    bs: Vec<B>,
    model: String,
    scenarios: Vec<String>,
    expect_gap: bool,
    workdir: PathBuf,
}

fn which(program: &str) -> Option<PathBuf> {
    let out = Command::new("/bin/sh")
        .args(["-c", "command -v \"$0\"", program])
        .output()
        .ok()?;
    let path = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !path.is_empty()).then(|| PathBuf::from(path))
}

/// `claude auth status` for a config folder: costs no tokens, reads no transcript.
fn signed_in(claude: &Path, home: &Path) -> bool {
    Command::new(claude)
        .args(["auth", "status"])
        .env("CLAUDE_CONFIG_DIR", home)
        .output()
        .ok()
        .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok())
        .is_some_and(|v| v["loggedIn"] == true)
}

fn expand(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var("HOME").unwrap()).join(rest),
        None => PathBuf::from(path),
    }
}

impl Env {
    fn from_env() -> Result<Env, String> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        if var("TAMMA_E2E_FAILOVER").as_deref() != Some("1") {
            return Err("set TAMMA_E2E_FAILOVER=1 to spend real usage on it".into());
        }
        let tammad = PathBuf::from(var("TAMMA_E2E_TAMMAD").ok_or("TAMMA_E2E_TAMMAD is not set")?);
        let version = Command::new(&tammad)
            .arg("--version")
            .output()
            .map_err(|e| format!("{} does not run: {e}", tammad.display()))?;
        if !version.status.success() {
            return Err(format!("{} --version failed", tammad.display()));
        }
        let claude = which(&var("TAMMA_E2E_CLAUDE_BIN").unwrap_or_else(|| "claude".into()))
            .ok_or("the claude program is not on PATH")?;
        let python = which("python3").ok_or("python3 is not on PATH (the wrappers need it)")?;
        let account_a =
            expand(&var("TAMMA_E2E_ACCOUNT_A").ok_or("TAMMA_E2E_ACCOUNT_A is not set")?);
        if !signed_in(&claude, &account_a) {
            return Err(format!(
                "account A ({}) is not signed in",
                account_a.display()
            ));
        }
        let model = var("TAMMA_E2E_MODEL").unwrap_or_else(|| "haiku".into());
        let mut bs = Vec::new();
        match var("TAMMA_E2E_ACCOUNT_B").map(|b| expand(&b)) {
            Some(b) if signed_in(&claude, &b) => bs.push(B {
                driver: "claude",
                bin: claude.clone(),
                home: Some(b),
                model: model.clone(),
            }),
            Some(b) => return Err(format!("account B ({}) is not signed in", b.display())),
            None => {}
        }
        for (driver, prefix) in [("opencode", "OPENCODE"), ("codex", "CODEX")] {
            match (
                var(&format!("TAMMA_E2E_{prefix}_BIN")),
                var(&format!("TAMMA_E2E_{prefix}_MODEL")),
            ) {
                (Some(bin), Some(m)) => bs.push(B {
                    driver,
                    bin: which(&bin).ok_or(format!("TAMMA_E2E_{prefix}_BIN does not run"))?,
                    home: (driver == "codex").then(|| {
                        expand(&var("TAMMA_E2E_CODEX_HOME").unwrap_or_else(|| "~/.codex".into()))
                    }),
                    model: m,
                }),
                (Some(_), None) => return Err(format!("TAMMA_E2E_{prefix}_MODEL is not set")),
                _ => {}
            }
        }
        if bs.is_empty() {
            return Err(
                "set TAMMA_E2E_ACCOUNT_B, TAMMA_E2E_OPENCODE_BIN or TAMMA_E2E_CODEX_BIN \
                        for account B"
                    .into(),
            );
        }
        Ok(Env {
            tammad,
            tammad_version: String::from_utf8_lossy(&version.stdout).trim().to_owned(),
            claude,
            python,
            account_a,
            bs,
            model,
            scenarios: var("TAMMA_E2E_SCENARIOS")
                .unwrap_or_else(|| "S1,S3,S4".into())
                .split(',')
                .map(|s| s.trim().to_uppercase())
                .collect(),
            expect_gap: var("TAMMA_E2E_EXPECT").as_deref() == Some("v0.1.44"),
            workdir: var("TAMMA_E2E_WORKDIR").map_or_else(std::env::temp_dir, PathBuf::from),
        })
    }
}

/// Account A's program: the real one, until a trip file says how its next turn ends.
const WRAPPER_A: &str = r#"import json, os, subprocess, sys, threading
REAL, TOOLS = sys.argv.pop(1), os.path.dirname(os.path.abspath(__file__))
with open(os.path.join(TOOLS, "a-argv.log"), "a") as f:
    f.write(json.dumps(sys.argv[1:]) + "\n")
trip = os.path.join(TOOLS, "trip-a")
turn = "stream-json" in " ".join(sys.argv)
if not (turn and os.path.exists(trip)):
    os.execv(REAL, [REAL] + sys.argv[1:])
mode = open(trip).read().strip()
os.remove(trip)
NOTICE = {"type": "result", "subtype": "success", "is_error": False,
          "result": "You've hit your limit · resets 5am", "session_id": "e2e-limit",
          "usage": {"input_tokens": 0, "output_tokens": 0}}
def say(v):
    sys.stdout.write(json.dumps(v) + "\n")
    sys.stdout.flush()
if mode == "start":
    sys.stdin.readline()
    say({"type": "system", "subtype": "init", "session_id": "e2e-limit"})
    say(NOTICE)
    sys.exit(0)
child = subprocess.Popen([REAL] + sys.argv[1:], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
def pump():
    try:
        for line in sys.stdin.buffer:
            child.stdin.write(line)
            child.stdin.flush()
    except Exception:
        pass
threading.Thread(target=pump, daemon=True).start()
for raw in child.stdout:
    sys.stdout.buffer.write(raw)
    sys.stdout.buffer.flush()
    try:
        v = json.loads(raw)
    except Exception:
        continue
    content = (v.get("message") or {}).get("content") if isinstance(v, dict) else None
    if v.get("type") == "user" and isinstance(content, list) and any(
            isinstance(c, dict) and c.get("type") == "tool_result" for c in content):
        child.kill()
        child.wait()
        with open(os.path.join(TOOLS, "a-cut.log"), "a") as f:
            f.write(json.dumps(content)[:2000] + "\n")
        say(NOTICE)
        sys.exit(0)
sys.exit(child.wait())
"#;

/// Account B's program: the real one, with a copy of its arguments and of what Tamma sends it.
const WRAPPER_B: &str = r#"import json, os, subprocess, sys, threading
REAL, TOOLS = sys.argv.pop(1), os.path.dirname(os.path.abspath(__file__))
with open(os.path.join(TOOLS, "b-argv.log"), "a") as f:
    f.write(json.dumps(sys.argv[1:]) + "\n")
log = open(os.path.join(TOOLS, "b-stdin.log"), "ab")
child = subprocess.Popen([REAL] + sys.argv[1:], stdin=subprocess.PIPE)
def pump():
    try:
        for line in sys.stdin.buffer:
            log.write(line)
            log.flush()
            child.stdin.write(line)
            child.stdin.flush()
        child.stdin.close()
    except Exception:
        pass
threading.Thread(target=pump, daemon=True).start()
sys.exit(child.wait())
"#;

struct Daemon {
    tammad: PathBuf,
    home: PathBuf,
    child: Child,
    secret: String,
}

impl Daemon {
    fn start(tammad: &Path, home: &Path) -> Daemon {
        let mut bytes = [0u8; 24];
        std::fs::File::open("/dev/urandom")
            .unwrap()
            .read_exact(&mut bytes)
            .unwrap();
        let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        StateRoot::open(home).unwrap();
        tamma_workflows::tutorial::testing::seed_finished(&home.join("workflows")).unwrap();
        let log = std::fs::File::create(home.with_extension("daemon.log")).unwrap();
        let mut child = Command::new(tammad)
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
        let _ = Command::new(&self.tammad)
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

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=e2e",
            "-c",
            "user.email=e2e@example.invalid",
        ])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// One scenario's setup: a daemon on a fresh Tamma folder, accounts A then B ranked for coding
/// work, a project repo, and a delegated coding thread with its own worktree.
struct Rig {
    daemon: Daemon,
    client: Client,
    tools: PathBuf,
    thread: String,
    worktree: PathBuf,
    a: &'static str,
    b: &'static str,
    /// Store position read up to when looking for approval requests.
    seen_seq: Value,
    /// Approvals the test gave, as a person would (`tool_name`), or why the daemon refused one.
    approved: Vec<String>,
}

async fn rig(env: &Env, b: &B, dir: &Path) -> Rig {
    let tools = dir.join("tools");
    let repo = dir.join("repo");
    for d in [&tools, &repo] {
        std::fs::create_dir_all(d).unwrap();
    }
    let wrapper = |name: &str, body: &str, real: &Path| -> PathBuf {
        let script = tools.join(format!("{name}.py"));
        std::fs::write(&script, body).unwrap();
        let program = tools.join(name);
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nexec '{}' '{}' '{}' \"$@\"\n",
                env.python.display(),
                script.display(),
                real.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        program
    };
    let a_program = wrapper("claude-a", WRAPPER_A, &env.claude);
    let b_program = wrapper(&format!("{}-b", b.driver), WRAPPER_B, &b.bin);

    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "# e2e\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    let daemon = Daemon::start(&env.tammad, &dir.join("tamma"));
    let mut client = daemon.client().await;
    call(&mut client, "governance.dial.set", json!({"value": 100})).await;
    let (a, b_id) = ("e2e-a", b.instance_id());
    call(
        &mut client,
        "provider.account.register",
        json!({"instance_id": a, "driver": "claude", "display_name": "E2E A",
               "account_home": {"custom": env.account_a}, "models": [env.model],
               "config": {"binary": a_program}}),
    )
    .await;
    let mut b_account = json!({"instance_id": b_id, "driver": b.driver, "display_name": "E2E B",
                               "models": [b.model], "config": {"binary": b_program}});
    if let Some(home) = &b.home {
        b_account["account_home"] = json!({"custom": home});
    }
    call(&mut client, "provider.account.register", b_account).await;
    let entries = json!([{"instance_id": a, "model": env.model},
                         {"instance_id": b_id, "model": b.model}]);
    for role in ["coder", "implementer", "developer"] {
        call(
            &mut client,
            "provider.routing.chain.set",
            json!({"chain": {"id": format!("e2e-{role}"), "scope": {"role": role},
                             "entries": entries}}),
        )
        .await;
    }
    let root = call(
        &mut client,
        "thread.create",
        json!({"title": "E2E failover", "role": "orc", "repo_path": repo, "project_id": "e2e"}),
    )
    .await;
    let child = call(
        &mut client,
        "thread.delegate",
        json!({"parent_thread_id": root["thread_id"], "role": "coder",
               "task": "Keep the release notes. For now reply READY without using any tools, \
                        then wait for instructions.",
               "isolation": "worktree", "confirmed": true,
               // Stays open for the next message instead of completing after one turn.
               "one_shot": false}),
    )
    .await;
    let mut rig = Rig {
        thread: child["thread"]["thread_id"].as_str().unwrap().to_owned(),
        worktree: PathBuf::from(child["thread"]["worktree_path"].as_str().unwrap()),
        daemon,
        client,
        tools,
        a,
        b: b_id,
        seen_seq: json!("0"),
        approved: Vec::new(),
    };
    // Delegating starts a first turn on the brief. Let it finish on A before a scenario sends
    // anything, so each scenario message gets a turn of its own instead of steering that one.
    rig.until_idle().await;
    rig
}

impl Rig {
    /// Sends `text` to the coding thread and runs its turn to the end.
    async fn turn(&mut self, text: &str) -> Value {
        let thread = self.thread.clone();
        let get = json!({"thread_id": thread});
        let before = attempts(&call(&mut self.client, "thread.get", get.clone()).await).len();
        call(
            &mut self.client,
            "thread.send",
            json!({"thread_id": thread, "text": text}),
        )
        .await;
        // The daemon runs the turn in the background: wait for its attempt to end.
        call(&mut self.client, "thread.drive", get.clone()).await;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
        let mut got = loop {
            let got = call(&mut self.client, "thread.get", get.clone()).await;
            let all = attempts(&got);
            let ended = all.len() > before
                && all
                    .last()
                    .is_some_and(|a| !matches!(a["state"].as_str(), Some("running" | "queued")));
            if ended || std::time::Instant::now() > deadline {
                break got;
            }
            self.approve_pending().await;
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        };
        got["transcript"] = call(
            &mut self.client,
            "thread.messages",
            json!({"thread_id": thread}),
        )
        .await["messages"]
            .clone();
        got
    }

    /// Waits (up to 5 minutes, answering approvals) until the thread has no turn running.
    async fn until_idle(&mut self) {
        let get = json!({"thread_id": self.thread});
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
        while std::time::Instant::now() < deadline {
            let got = call(&mut self.client, "thread.get", get.clone()).await;
            if got["thread"]["work_state"] == "idle" {
                return;
            }
            self.approve_pending().await;
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
        panic!("the delegated thread did not settle within 5 minutes");
    }

    /// Answers the turn's tool approvals as the person at the Desktop would: allow.
    async fn approve_pending(&mut self) {
        loop {
            let page = call(
                &mut self.client,
                "events.replay",
                json!({"types": ["PROVIDER_RUN.TURN.STREAMED"], "after_seq": self.seen_seq,
                       "limit": 128}),
            )
            .await;
            for e in page["events"].as_array().into_iter().flatten() {
                let p = &e["payload"];
                if p["event"]["type"] == "approval_requested" {
                    let answer = json!({"turn_id": p["turnId"], "decision": "allow_once",
                                        "request_id": p["event"]["request_id"]});
                    let tool = p["event"]["tool_name"].as_str().unwrap_or_default();
                    match self
                        .client
                        .call("provider.turn.approval.respond", answer)
                        .await
                    {
                        Ok(_) => self.approved.push(tool.to_owned()),
                        Err(e) => {
                            let why = format!("{tool}: refused: {e:?}");
                            eprintln!("approval answer {why}");
                            self.approved.push(why);
                        }
                    }
                }
            }
            if page["next_after_seq"].is_string() || page["next_after_seq"].is_number() {
                self.seen_seq = page["next_after_seq"].clone();
            }
            if page["has_more"] != json!(true) {
                return;
            }
        }
    }

    fn trip(&self, mode: &str) {
        std::fs::write(self.tools.join("trip-a"), mode).unwrap();
    }

    fn log(&self, name: &str) -> String {
        std::fs::read_to_string(self.tools.join(name)).unwrap_or_default()
    }

    fn notes(&self) -> String {
        std::fs::read_to_string(self.worktree.join("notes.txt")).unwrap_or_default()
    }
}

/// The agent's last reply (`thread.messages` lists an attempt's reply as its `output`).
fn last_reply(thread: &Value) -> String {
    thread["transcript"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .find_map(|m| m["output"].as_str().filter(|o| !o.trim().is_empty()))
        .unwrap_or_default()
        .to_owned()
}

fn attempts(thread: &Value) -> Vec<Value> {
    thread["attempts"].as_array().cloned().unwrap_or_default()
}

/// Collects failed checks instead of stopping at the first one, so a report says everything.
struct Checks(Vec<String>);

impl Checks {
    fn check(&mut self, ok: bool, what: impl Into<String>) {
        if !ok {
            self.0.push(what.into());
        }
    }
}

async fn run(env: &Env, scenario: &str, b: &B) -> Value {
    let dir = tempfile::Builder::new()
        .prefix("tamma-e2e-failover-")
        .tempdir_in(&env.workdir)
        .unwrap();
    let dir_path = dir.path().canonicalize().unwrap();
    let mut rig = rig(env, b, &dir_path).await;
    let codename = format!("ZEBRA-{}", rig.daemon.secret[..6].to_uppercase());
    let mut checks = Checks(Vec::new());
    let observed = match scenario {
        "S3" => s3(env, &mut rig, &codename, &mut checks).await,
        _ => s1(&mut rig, &codename, &mut checks).await,
    };
    let events = all_events(&mut rig.client).await;
    let failover: Vec<Value> = events
        .iter()
        .filter(|e| {
            let t = e["type"].as_str().unwrap_or_default();
            t.starts_with("PROVIDER.QUOTA")
                || t.starts_with("PROVIDER_FAILOVER")
                || t.starts_with("PROVIDER.FAILOVER")
                || t.starts_with("CONTEXT_HANDOFF")
                || t == "PROVIDER_RUN.FINISH.FAILED"
                || t.contains("RECONCILE")
        })
        .map(|e| json!({"type": e["type"], "payload": e["payload"]}))
        .collect();
    let prepared = failover
        .iter()
        .find(|e| e["type"] == "CONTEXT_HANDOFF.PREPARE.SUCCEEDED");
    if scenario != "S3" || !env.expect_gap {
        checks.check(
            failover.iter().any(|e| {
                e["type"] == "PROVIDER.QUOTA.EXHAUSTED" && e["payload"]["accountId"] == rig.a
            }),
            "PROVIDER.QUOTA.EXHAUSTED for account A",
        );
        checks.check(
            prepared.is_some_and(|e| e["payload"]["targetInstanceId"] == rig.b),
            "a handoff prepared for account B",
        );
    }
    let report = json!({
        "scenario": scenario,
        "tammad": env.tammad_version,
        "account_b": b.driver,
        "observed": observed,
        "approvals_given": rig.approved,
        "failover_events": failover,
        "failed_checks": checks.0,
    });
    drop(rig);
    // A failed scenario keeps its folder (daemon log, wrapper logs, worktree) for a look.
    if report["failed_checks"]
        .as_array()
        .is_some_and(|f| !f.is_empty())
    {
        println!("live_failover_handoff: kept {}", dir.keep().display());
    }
    report
}

/// S1 and S4: A is out of usage when the second turn starts.
async fn s1(rig: &mut Rig, codename: &str, checks: &mut Checks) -> Value {
    let first = rig
        .turn(&format!(
            "Remember this for later: the release codename is {codename}. Create the file \
             notes.txt containing exactly one line: step1. Then reply OK."
        ))
        .await;
    let first_attempts = attempts(&first);
    checks.check(
        first_attempts
            .last()
            .is_some_and(|a| a["provider_instance_id"] == rig.a),
        "turn 1 ran on account A",
    );
    rig.trip("start");
    let second = rig
        .turn(
            "Append the release codename to notes.txt as a new line, then reply with the \
             codename only.",
        )
        .await;
    let last = attempts(&second).last().cloned().unwrap_or_default();
    let reply = last_reply(&second);
    // What B was sent: on stdin (Claude) or as arguments (OpenCode).
    let b_stdin = rig.log("b-stdin.log") + &rig.log("b-argv.log");
    let b_argv = rig.log("b-argv.log");
    let notes = rig.notes();
    checks.check(
        last["provider_instance_id"] == rig.b,
        "turn 2 ran on account B",
    );
    checks.check(reply.contains(codename), "B's reply names the codename");
    checks.check(
        notes.starts_with("step1"),
        "notes.txt still starts with step1 (same worktree)",
    );
    checks.check(
        notes.contains(codename),
        "B appended the codename to notes.txt",
    );
    checks.check(
        b_stdin.contains("tamma-context-handoff") && b_stdin.contains(codename),
        "B was handed the earlier turn (handoff block with the codename)",
    );
    checks.check(!b_argv.contains("--resume"), "B did not resume A's session");
    json!({
        "turn1_attempts": first_attempts,
        "turn2_attempt": last,
        "reply": reply,
        "notes": notes,
        "b_got_handoff": b_stdin.contains("tamma-context-handoff"),
    })
}

/// S3: A is cut off after its first tool ran.
async fn s3(env: &Env, rig: &mut Rig, codename: &str, checks: &mut Checks) -> Value {
    rig.trip("mid");
    let thread = rig
        .turn(&format!(
            "Use your tools for each step. First create the file notes.txt containing exactly \
             one line: step1. Then append a second line: {codename}. Then reply DONE."
        ))
        .await;
    let all = attempts(&thread);
    let last = all.last().cloned().unwrap_or_default();
    // What B was sent: on stdin (Claude) or as arguments (OpenCode).
    let b_stdin = rig.log("b-stdin.log") + &rig.log("b-argv.log");
    let notes = rig.notes();
    let cut = rig.log("a-cut.log");
    checks.check(!cut.is_empty(), "A was cut off after a tool ran");
    if env.expect_gap {
        checks.check(
            all.iter().all(|a| a["provider_instance_id"] != rig.b),
            "v0.1.44: B never took the turn over",
        );
        checks.check(
            last["state"] != "completed",
            "v0.1.44: the turn did not finish",
        );
    } else {
        checks.check(
            last["provider_instance_id"] == rig.b,
            "B took the same turn over",
        );
        checks.check(last["state"] == "completed", "B finished the turn");
        checks.check(
            b_stdin.contains("Continue the task from where it stopped"),
            "B was told to continue, not restart",
        );
        checks.check(
            b_stdin.contains("notes.txt"),
            "B was told which file A touched",
        );
        checks.check(
            notes.lines().filter(|l| l.trim() == "step1").count() == 1 && notes.contains(codename),
            "notes.txt has step1 once and the codename (work continued, not redone)",
        );
        checks.check(
            git(&rig.worktree, &["rev-parse", "--abbrev-ref", "HEAD"]) != "HEAD",
            "the worktree is still on its branch",
        );
    }
    json!({
        "attempts": all,
        "thread_state": thread["thread"]["state"],
        "reply": last_reply(&thread),
        "notes": notes,
        "a_cut_after": cut.lines().next().unwrap_or_default().chars().take(300).collect::<String>(),
        "b_told_to_continue": b_stdin.contains("Continue the task from where it stopped"),
    })
}
