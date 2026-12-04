//! #246: in an unattended data folder, reading the roles and adding a Codex, OpenCode or ACP
//! account run only quiet checks (sign-in status, model list, version). Those programs are
//! tracked, but they never seal the folder; the first turn still does. An account with its own
//! program, arguments, status command or variables could run anything: its checks seal. A
//! process a quiet check left for reuse is reused only after sealing.
use super::*;
use crate::driver::ProviderDriver as _;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct Fixture {
    dir: tempfile::TempDir,
    hub: Arc<ProviderHub>,
    refreshed: std::sync::mpsc::Receiver<String>,
    seals: Arc<AtomicUsize>,
    /// While set, the seal hook fails (a read-only folder).
    fail: Arc<AtomicBool>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        for name in ["codex", "opencode", "kimi", "claude"] {
            let path = bin.join(name);
            std::fs::write(&path, include_str!("../../tests/fixtures/fake_cli.py")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut config = HubConfig::new(dir.path().join("providers"));
        let mut env = vec![(
            "PATH".to_owned(),
            format!("{}:/usr/bin:/bin", bin.display()),
        )];
        env.extend(
            ["HOME", "USERPROFILE", "CODEX_HOME", "GEMINI_HOME"]
                .map(|k| (k.to_owned(), dir.path().join(k).display().to_string())),
        );
        config.ambient = AmbientEnv::Fixed(env);
        let (tx, refreshed) = std::sync::mpsc::channel();
        let hub = Arc::new(
            ProviderHub::open(
                config,
                Arc::new(move |e: ProviderEvent| {
                    if e.event_type == ev::ACCOUNT_MODELS_REFRESHED {
                        if let Some(id) = e.payload["provider_instance_id"].as_str() {
                            let _ = tx.send(id.to_owned());
                        }
                    }
                }),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        );
        let seals = Arc::new(AtomicUsize::new(0));
        let fail = Arc::new(AtomicBool::new(false));
        let (counted, failing) = (seals.clone(), fail.clone());
        hub.agent_pids.set_seal_hook(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            if failing.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("read-only folder"));
            }
            Ok(())
        });
        Fixture {
            dir,
            hub,
            refreshed,
            seals,
            fail,
        }
    }

    /// Adds an account and waits for the model list its registration starts.
    fn add(&self, id: &str, driver: &str) {
        self.add_with(id, driver, json!({}));
    }

    /// [`Self::add`] with more registration fields (`config`, `env`).
    fn add_with(&self, id: &str, driver: &str, extra: Value) {
        let mut spec = json!({"instance_id": id, "driver": driver, "account_home": "isolated"});
        for (k, v) in extra.as_object().unwrap() {
            spec[k] = v.clone();
        }
        self.hub
            .register(serde_json::from_value(spec).unwrap())
            .unwrap();
        let done = self
            .refreshed
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        assert_eq!(done, id);
    }

    fn account(&self, id: &str) -> ProviderInstance {
        self.hub.lock().state.registry.live(id).unwrap().clone()
    }

    fn count(&self, needle: &str) -> usize {
        self.calls().lines().filter(|l| *l == needle).count()
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("bin/calls")).unwrap_or_default()
    }

    fn assert_unsealed(&self) {
        assert_eq!(self.seals.load(Ordering::SeqCst), 0, "{}", self.calls());
        assert!(!self.hub.agent_pids.ever_registered());
    }
}

#[test]
fn adding_codex_opencode_and_acp_accounts_never_seals() {
    let f = Fixture::new();
    f.add("codex-work", "codex");
    f.add("opencode-work", "opencode");
    f.add("kimi-work", "acpRegistry:kimi-code");
    let calls = f.calls();
    // The model lists really ran, each through its own program.
    assert!(calls.contains("codex app-server"), "{calls}");
    assert!(calls.contains("opencode models"), "{calls}");
    assert!(calls.contains("kimi acp"), "{calls}");
    f.assert_unsealed();
    let codex = f
        .hub
        .lock()
        .state
        .registry
        .live("codex-work")
        .unwrap()
        .clone();
    assert!(codex.models.iter().any(|m| m == "gpt-5-codex"), "{codex:?}");
}

#[test]
fn reading_roles_and_checking_accounts_never_seal() {
    let f = Fixture::new();
    f.add("codex-work", "codex");
    f.add("opencode-work", "opencode");
    let roles = f.hub.roles(RolesGetSpec::default());
    let calls = f.calls();
    // The sign-in checks behind the suggested order really ran.
    assert!(calls.contains("codex login status"), "{calls}");
    assert!(calls.contains("opencode auth list"), "{calls}");
    assert!(
        roles["suggested"].to_string().contains("codex-work"),
        "{roles}"
    );
    f.hub.setup_check("codex-work").unwrap();
    f.hub.status("opencode-work").unwrap();
    f.hub.refresh_identity("codex-work");
    f.hub.models_refresh("opencode-work").unwrap();
    assert!(f.calls().contains("opencode --version"), "{}", f.calls());
    f.assert_unsealed();
    // Nothing a quiet check started is still tracked.
    assert!(f.hub.agent_pids.snapshot().is_empty());

    // Sealing is unchanged for what it protects against: the first turn seals.
    let spec: TurnSpec =
        serde_json::from_value(json!({"workflow_id": "wf", "input": "hi", "role": "implementer"}))
            .unwrap();
    let _ = f.hub.run_turn(spec);
    assert_eq!(f.seals.load(Ordering::SeqCst), 1);
    assert!(f.hub.agent_pids.ever_registered());
}

/// An account whose checks could run a model, a prompt or another program (its own status
/// command, program, arguments or variables) seals before them, like a turn.
#[test]
fn an_account_with_its_own_commands_seals_when_checked() {
    // A program set by path is outside Tamma's folder (one inside it is never run); it logs
    // its calls beside itself.
    let tools = tempfile::tempdir().unwrap();
    let program = tools.path().join("codex");
    std::fs::write(&program, include_str!("../../tests/fixtures/fake_cli.py")).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let tools_calls = tools.path().join("calls");
    let codex = program.display().to_string();
    let bin = move |_: &Fixture| codex.clone();
    // (driver, its program, registration fields, the command line the check must have run)
    type Case = (
        &'static str,
        &'static str,
        Box<dyn Fn(&Fixture) -> Value>,
        Option<&'static str>,
    );
    let cases: [Case; 6] = [
        (
            "claude",
            "claude",
            Box::new(
                |_| json!({"config": {"auth_status_args": ["-p", "prompt", "--dangerously-skip-permissions"]}}),
            ),
            Some("claude -p prompt --dangerously-skip-permissions"),
        ),
        (
            "codex",
            "codex",
            Box::new(|_| json!({"config": {"auth_status_args": ["exec", "prompt"]}})),
            Some("codex exec prompt"),
        ),
        (
            "opencode",
            "opencode",
            Box::new(|_| json!({"config": {"auth_status_args": ["run", "prompt"]}})),
            Some("opencode run prompt"),
        ),
        (
            "codex",
            "codex",
            Box::new(move |f| json!({"config": {"binary": bin(f)}})),
            None,
        ),
        (
            "opencode",
            "opencode",
            Box::new(|_| json!({"config": {"args": ["--print-logs"]}})),
            None,
        ),
        (
            "codex",
            "codex",
            Box::new(|_| json!({"env": {"MY_REGION": "eu"}})),
            None,
        ),
    ];
    for (n, (driver, program, extra, ran)) in cases.iter().enumerate() {
        let f = Fixture::new();
        let _ = std::fs::remove_file(&tools_calls);
        f.add_with("work", driver, extra(&f));
        assert!(!f.account("work").runs_builtin_commands(), "case #{n}");
        f.hub.setup_check("work").unwrap();
        let _ = f.hub.roles(RolesGetSpec::default());
        let calls = f.calls() + &std::fs::read_to_string(&tools_calls).unwrap_or_default();
        assert!(calls.contains(program), "case #{n}: {calls}");
        if let Some(ran) = ran {
            assert!(calls.lines().any(|l| l == *ran), "case #{n}: {calls}");
        }
        assert_eq!(f.seals.load(Ordering::SeqCst), 1, "case #{n}: {calls}");
        assert!(f.hub.agent_pids.ever_registered(), "case #{n}");
    }
}

/// A Codex app-server a quiet check left in the pool is reused by a sealing context only after
/// the folder is sealed, and not at all when sealing fails.
#[test]
fn codex_reuses_a_pooled_process_only_after_sealing() {
    let f = Fixture::new();
    f.add("codex-work", "codex");
    let inst = f.account("codex-work");
    let driver = crate::drivers::codex::CodexDriver::new();
    let quiet = f.hub.quiet_context(&inst).unwrap();
    assert_eq!(
        driver.discover_models(&quiet).unwrap(),
        vec!["gpt-5-codex".to_owned()]
    );
    assert_eq!(driver.idle_sessions(), 1);
    f.assert_unsealed();
    let started = f.count("codex app-server");

    let sealing = f.hub.context(&inst).unwrap();
    f.fail.store(true, Ordering::SeqCst);
    let refused = driver.discover_models(&sealing).unwrap_err();
    assert!(refused.message.contains("unattended setup"), "{refused:?}");
    assert_eq!(f.seals.load(Ordering::SeqCst), 1);
    // Not reused, and nothing new started.
    assert_eq!(driver.idle_sessions(), 1);
    assert_eq!(f.count("codex app-server"), started);

    f.fail.store(false, Ordering::SeqCst);
    driver.discover_models(&sealing).unwrap();
    assert_eq!(f.seals.load(Ordering::SeqCst), 2);
    // The pooled process served it: reused (after sealing), not started again.
    assert_eq!(f.count("codex app-server"), started);
    assert_eq!(driver.idle_sessions(), 1);
}

/// The same for an ACP agent's pooled process.
#[test]
fn acp_reuses_a_pooled_process_only_after_sealing() {
    let f = Fixture::new();
    f.add("kimi-work", "acpRegistry:kimi-code");
    let inst = f.account("kimi-work");
    let driver = crate::drivers::AcpDriver::new(inst.driver.clone());
    let quiet = f.hub.quiet_context(&inst).unwrap();
    // The stand-in advertises no models; its initialized process is pooled all the same.
    let _ = driver.discover_models(&quiet);
    assert_eq!(driver.idle_sessions(), 1);
    f.assert_unsealed();
    let started = f.count("kimi acp");

    let sealing = f.hub.context(&inst).unwrap();
    f.fail.store(true, Ordering::SeqCst);
    let refused = driver.discover_models(&sealing).unwrap_err();
    assert!(refused.message.contains("unattended setup"), "{refused:?}");
    assert_eq!(f.seals.load(Ordering::SeqCst), 1);
    assert_eq!(driver.idle_sessions(), 1);
    assert_eq!(f.count("kimi acp"), started);

    f.fail.store(false, Ordering::SeqCst);
    let reused = driver.discover_models(&sealing).unwrap_err();
    assert!(!reused.message.contains("unattended setup"), "{reused:?}");
    assert_eq!(f.seals.load(Ordering::SeqCst), 2);
    assert_eq!(f.count("kimi acp"), started);
    assert_eq!(driver.idle_sessions(), 1);
}
