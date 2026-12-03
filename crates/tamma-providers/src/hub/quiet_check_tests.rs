//! #246: in an unattended data folder, reading the roles and adding a Codex, OpenCode or ACP
//! account run only quiet checks (sign-in status, model list, version). Those programs are
//! tracked, but they never seal the folder; the first turn still does.
use super::*;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture {
    dir: tempfile::TempDir,
    hub: Arc<ProviderHub>,
    refreshed: std::sync::mpsc::Receiver<String>,
    seals: Arc<AtomicUsize>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        for name in ["codex", "opencode", "kimi"] {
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
        let counted = seals.clone();
        hub.agent_pids.set_seal_hook(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        Fixture {
            dir,
            hub,
            refreshed,
            seals,
        }
    }

    /// Adds an account and waits for the model list its registration starts.
    fn add(&self, id: &str, driver: &str) {
        self.hub
            .register(
                serde_json::from_value(
                    json!({"instance_id": id, "driver": driver, "account_home": "isolated"}),
                )
                .unwrap(),
            )
            .unwrap();
        let done = self
            .refreshed
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        assert_eq!(done, id);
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
