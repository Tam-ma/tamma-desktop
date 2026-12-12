//! **Install** on Settings > Providers: action `provider.cli.install`, governed like every other
//! action (its level is the matrix entry's; the person's dial and overrides decide).
//!
//! | Method | Purpose |
//! |---|---|
//! | `provider.cli.install.plan` | The reviewed command for a driver on this computer, exactly what would start, and how the dial decides it |
//! | `provider.cli.install` | Starts it in a terminal the person watches and answers (Desktop session only) |
//!
//! The person always sees the command first: the plan is what Settings shows. At or under the
//! dial, **Install** starts it; above the dial Settings asks the person to confirm the command
//! (`confirmed`); an action turned off is refused. When Tamma itself runs as an administrator
//! the installer would too, so that needs its own yes (`allow_elevation`). Afterwards Settings
//! detects the tool again and goes on to sign-in.

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_providers::hub::CliInstallLaunch;
use tamma_providers::ProviderHub;
use tamma_workflows::governance::{resolve_threshold, AutonomyPolicy, Decision};

use super::rpc::RpcError;

/// The action's id in the matrix.
pub(crate) const ACTION_ID: &str = "provider.cli.install";

/// How the dial decides an install right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Gate {
    pub decision: Decision,
    pub level: u8,
    pub dial: u8,
}

impl Gate {
    /// The decision for `provider.cli.install` under `policy` (already tutorial-gated).
    pub(crate) fn from_policy(policy: &AutonomyPolicy) -> Self {
        let r = resolve_threshold(
            tamma_workflows::governance::shipped_catalog(),
            policy,
            ACTION_ID,
            policy.global_dial,
        );
        Gate {
            decision: r.decision,
            level: r.min_autonomy,
            dial: r.dial,
        }
    }

    /// Without the workflow service there is no dial to read: always ask.
    pub(crate) fn ask_always() -> Self {
        Gate {
            decision: Decision::Human,
            level: tamma_workflows::governance::ALWAYS_HUMAN,
            dial: 0,
        }
    }

    fn wire(self) -> &'static str {
        match self.decision {
            Decision::Automated => "run",
            Decision::Human => "ask",
            Decision::Denied => "refuse",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlanParams {
    pub driver: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DirectInstallParams {
    pub driver: String,
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default)]
    pub allow_elevation: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InstallParams {
    pub driver: String,
    /// The person confirmed the command shown to them (needed above the dial).
    #[serde(default)]
    pub confirmed: bool,
    /// The person agreed to run the installer with Tamma's administrator rights.
    #[serde(default)]
    pub allow_elevation: bool,
    #[serde(default)]
    pub rows: Option<u16>,
    #[serde(default)]
    pub cols: Option<u16>,
}

/// Starts an install's program; the daemon's is a terminal (`tamma_pty`), tests use a fake.
pub(crate) trait InstallRunner {
    /// Starts `launch` and returns the terminal's description.
    fn start(&self, launch: CliInstallLaunch, rows: u16, cols: u16) -> Result<Value, RpcError>;
}

/// The daemon's runner: a terminal the person watches and types into.
pub(crate) struct PtyRunner<'a>(pub &'a tamma_pty::PtySupervisor);

impl InstallRunner for PtyRunner<'_> {
    fn start(&self, launch: CliInstallLaunch, rows: u16, cols: u16) -> Result<Value, RpcError> {
        let term = self
            .0
            .spawn_login(
                launch.cwd,
                tamma_pty::SpawnRequest {
                    argv: Some(launch.argv),
                    env: launch.env,
                    size: Some(tamma_pty::TermSize { rows, cols }),
                    workflow_id: None,
                    worktree_id: None,
                    user_opened: false,
                },
            )
            .map_err(super::terminal::pty_error)?;
        Ok(serde_json::to_value(term.info()).unwrap_or(Value::Null))
    }
}

/// What the person said and what this install needs, for [`authorize`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Consent {
    /// The provider's terms bind on installing: always confirmed by the person.
    pub terms_on_install: bool,
    /// Tamma runs as an administrator.
    pub elevated: bool,
    pub confirmed: bool,
    pub allow_elevation: bool,
}

/// Whether the install may start: the dial's decision, the person's confirmation (always, for
/// a provider whose terms bind on installing), and their yes to administrator rights when Tamma
/// has them.
pub(crate) fn authorize(gate: Gate, c: Consent) -> Result<(), RpcError> {
    let (confirmed, elevated, allow_elevation) = (c.confirmed, c.elevated, c.allow_elevation);
    if c.terms_on_install && !confirmed && gate.decision != Decision::Denied {
        return Err(refusal(
            "confirm",
            "Installing means accepting this provider's terms. Read them, then confirm.",
        ));
    }
    match gate.decision {
        Decision::Denied => {
            return Err(refusal(
                "refused",
                "Installing provider tools is turned off in your automation settings.",
            ))
        }
        Decision::Human if !confirmed => {
            return Err(refusal(
                "confirm",
                "Check the install command, then confirm it to run.",
            ))
        }
        Decision::Human | Decision::Automated => {}
    }
    if elevated && !allow_elevation {
        return Err(refusal(
            "elevation",
            "Tamma is running as an administrator, so the installer would too. Allow it, or install from a normal window.",
        ));
    }
    Ok(())
}

fn refusal(reason: &str, message: &str) -> RpcError {
    RpcError::new(ErrorCode::Conflict, message)
        .with_data(json!({"reason": reason, "action": ACTION_ID}))
}

fn hub_error(e: tamma_providers::HubError) -> RpcError {
    let err = RpcError::new(e.code, e.message);
    match e.data {
        Some(d) => err.with_data(d),
        None => err,
    }
}

/// `provider.cli.install.plan`.
pub(crate) fn plan(hub: &ProviderHub, gate: Gate, p: PlanParams) -> Result<Value, RpcError> {
    let plan = hub.cli_install_plan(&p.driver).map_err(hub_error)?;
    let mut v = serde_json::to_value(plan).unwrap_or(Value::Null);
    if let Some(o) = v.as_object_mut() {
        o.insert(
            "governance".into(),
            json!({
                "action": ACTION_ID,
                "decision": gate.wire(),
                "level": gate.level,
                "dial": gate.dial,
            }),
        );
    }
    Ok(v)
}

/// `provider.cli.install`: checks the gate, then starts exactly the reviewed command.
pub(crate) fn start(
    hub: &ProviderHub,
    runner: &dyn InstallRunner,
    gate: Gate,
    elevated: bool,
    p: InstallParams,
) -> Result<Value, RpcError> {
    // A provider without a reviewed command is refused before anything else.
    let launch = hub.cli_install_launch(&p.driver).map_err(hub_error)?;
    authorize(
        gate,
        Consent {
            terms_on_install: launch.terms_on_install,
            elevated,
            confirmed: p.confirmed,
            allow_elevation: p.allow_elevation,
        },
    )?;
    let command = launch.command.clone();
    let argv = launch.argv.clone();
    let rows = p.rows.unwrap_or(24).clamp(4, 200);
    let cols = p.cols.unwrap_or(88).clamp(20, 500);
    let terminal = runner.start(launch, rows, cols)?;
    tracing::info!(driver = %p.driver, action = ACTION_ID, "provider tool install started");
    Ok(json!({
        "driver": p.driver,
        "command": command,
        "argv": argv,
        "terminal": terminal,
    }))
}

/// `provider.cli.install.direct`: checks the exact same `provider.cli.install` governance gate,
/// then downloads, verifies checksum, and installs the official CLI binary directly.
pub(crate) fn start_direct(
    hub: &ProviderHub,
    gate: Gate,
    elevated: bool,
    p: DirectInstallParams,
) -> Result<Value, RpcError> {
    let terms_on_install =
        ProviderHub::cli_install_direct_terms_on_install(&p.driver).map_err(hub_error)?;
    authorize(
        gate,
        Consent {
            terms_on_install,
            elevated,
            confirmed: p.confirmed,
            allow_elevation: p.allow_elevation,
        },
    )?;
    let result = hub.cli_install_direct(&p.driver).map_err(hub_error)?;
    let _ = crate::tool_path::refresh(true);
    tracing::info!(
        driver = %result.driver,
        version = %result.version,
        action = ACTION_ID,
        "provider tool direct verified install completed"
    );
    Ok(serde_json::to_value(result).unwrap_or(Value::Null))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::cell::RefCell;

    use tamma_providers::cli_install::{recipe, Platform};
    use tamma_providers::{AmbientEnv, DriverKind, HubConfig};

    use super::*;

    /// Records what would have started, instead of starting it.
    #[derive(Default)]
    struct FakeRunner(RefCell<Vec<(CliInstallLaunch, u16, u16)>>);

    impl InstallRunner for FakeRunner {
        fn start(&self, launch: CliInstallLaunch, rows: u16, cols: u16) -> Result<Value, RpcError> {
            self.0.borrow_mut().push((launch, rows, cols));
            Ok(json!({"terminal_id": "t1"}))
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        hub: ProviderHub,
        env: Vec<(String, String)>,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let home_var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let env = vec![
            ("PATH".to_owned(), home.display().to_string()),
            (home_var.to_owned(), home.display().to_string()),
            ("SystemRoot".to_owned(), r"C:\Win".to_owned()),
            ("LANG".to_owned(), "C".to_owned()),
        ];
        let mut config = HubConfig::new(dir.path().join("providers"));
        config.ambient = AmbientEnv::Fixed(env.clone());
        let hub = ProviderHub::open(
            config,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap();
        Fixture {
            _dir: dir,
            hub,
            env,
        }
    }

    const RUN: Gate = Gate {
        decision: Decision::Automated,
        level: 90,
        dial: 100,
    };
    const ASK: Gate = Gate {
        decision: Decision::Human,
        level: 90,
        dial: 75,
    };
    const OFF: Gate = Gate {
        decision: Decision::Denied,
        level: 90,
        dial: 100,
    };

    fn install(driver: &str, confirmed: bool, allow_elevation: bool) -> InstallParams {
        InstallParams {
            driver: driver.to_owned(),
            confirmed,
            allow_elevation,
            rows: Some(30),
            cols: Some(100),
        }
    }

    fn reason(e: &RpcError) -> &str {
        e.data.as_ref().unwrap()["reason"].as_str().unwrap()
    }

    use std::sync::Arc;

    #[test]
    fn at_or_under_the_dial_it_starts_exactly_the_reviewed_command() {
        let f = fixture();
        let runner = FakeRunner::default();
        let out = start(
            &f.hub,
            &runner,
            RUN,
            false,
            install("claudeAgent", false, false),
        )
        .unwrap();
        let platform = Platform::current().unwrap();
        let r = recipe(&DriverKind::ClaudeAgent, platform).unwrap();
        let started = runner.0.borrow();
        assert_eq!(started.len(), 1);
        let (launch, rows, cols) = &started[0];
        assert_eq!(launch.argv, r.launch(&f.env).unwrap().argv);
        assert_eq!(
            launch.env, f.env,
            "the person's own environment, nothing added"
        );
        assert_eq!(
            launch.cwd,
            std::path::PathBuf::from(&f.env[1].1),
            "from the home folder"
        );
        assert_eq!((*rows, *cols), (30, 100));
        assert_eq!(out["command"], r.documented);
        assert_eq!(out["argv"], json!(launch.argv));
        assert_eq!(out["terminal"]["terminal_id"], "t1");
    }

    #[test]
    fn above_the_dial_it_waits_for_the_persons_confirmation() {
        let f = fixture();
        let runner = FakeRunner::default();
        let e = start(&f.hub, &runner, ASK, false, install("codex", false, false)).unwrap_err();
        assert_eq!(reason(&e), "confirm");
        assert!(runner.0.borrow().is_empty(), "nothing started");
        start(&f.hub, &runner, ASK, false, install("codex", true, false)).unwrap();
        assert_eq!(runner.0.borrow().len(), 1);
    }

    #[test]
    fn turned_off_it_never_starts_even_when_confirmed() {
        let f = fixture();
        let runner = FakeRunner::default();
        let e = start(&f.hub, &runner, OFF, false, install("codex", true, true)).unwrap_err();
        assert_eq!(reason(&e), "refused");
        assert!(runner.0.borrow().is_empty());
    }

    #[test]
    fn terms_that_bind_on_installing_are_always_confirmed_by_the_person() {
        let f = fixture();
        let runner = FakeRunner::default();
        let e = start(
            &f.hub,
            &runner,
            RUN,
            false,
            install("antigravity", false, false),
        )
        .unwrap_err();
        assert_eq!(reason(&e), "confirm");
        assert!(runner.0.borrow().is_empty());
        start(
            &f.hub,
            &runner,
            RUN,
            false,
            install("antigravity", true, false),
        )
        .unwrap();
        assert_eq!(runner.0.borrow().len(), 1);
    }

    #[test]
    fn running_as_an_administrator_asks_before_the_installer_gets_those_rights() {
        let f = fixture();
        let runner = FakeRunner::default();
        let e = start(
            &f.hub,
            &runner,
            RUN,
            true,
            install("claudeAgent", true, false),
        )
        .unwrap_err();
        assert_eq!(reason(&e), "elevation");
        assert!(runner.0.borrow().is_empty());
        start(
            &f.hub,
            &runner,
            RUN,
            true,
            install("claudeAgent", true, true),
        )
        .unwrap();
        assert_eq!(runner.0.borrow().len(), 1);
    }

    #[test]
    fn a_provider_without_a_reviewed_command_is_refused_and_nothing_starts() {
        let f = fixture();
        let runner = FakeRunner::default();
        for driver in ["cursor", "acpRegistry:goose"] {
            let e = start(&f.hub, &runner, RUN, false, install(driver, true, true)).unwrap_err();
            assert_eq!(e.code, ErrorCode::NotFound.code(), "{driver}");
            assert!(plan(
                &f.hub,
                RUN,
                PlanParams {
                    driver: driver.into()
                }
            )
            .is_err());
        }
        assert!(runner.0.borrow().is_empty());
    }

    #[test]
    fn the_plan_carries_the_command_and_the_dials_decision() {
        let f = fixture();
        let v = plan(
            &f.hub,
            ASK,
            PlanParams {
                driver: "antigravity".into(),
            },
        )
        .unwrap();
        let r = recipe(&DriverKind::Antigravity, Platform::current().unwrap()).unwrap();
        assert_eq!(v["command"], r.documented);
        assert_eq!(v["argv"], json!(r.launch(&f.env).unwrap().argv));
        assert_eq!(v["terms_on_install"], true);
        assert_eq!(
            v["governance"],
            json!({"action": ACTION_ID, "decision": "ask", "level": 90, "dial": 75})
        );
        let v = plan(
            &f.hub,
            RUN,
            PlanParams {
                driver: "claudeAgent".into(),
            },
        )
        .unwrap();
        assert_eq!(v["governance"]["decision"], "run");
        let v = plan(
            &f.hub,
            OFF,
            PlanParams {
                driver: "claudeAgent".into(),
            },
        )
        .unwrap();
        assert_eq!(v["governance"]["decision"], "refuse");
    }

    #[test]
    fn the_matrix_level_and_the_dial_decide() {
        let mut policy = AutonomyPolicy {
            global_dial: 75,
            ..AutonomyPolicy::default()
        };
        let g = Gate::from_policy(&policy);
        assert_eq!((g.decision, g.level, g.dial), (Decision::Human, 90, 75));
        policy.global_dial = 90;
        assert_eq!(Gate::from_policy(&policy).decision, Decision::Automated);
        assert_eq!(Gate::ask_always().decision, Decision::Human);
    }
}
