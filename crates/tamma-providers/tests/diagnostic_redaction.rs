//! Account and launch diagnostics may be displayed or recorded by the daemon.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use tamma_providers::driver::McpServerSpec;
use tamma_providers::drivers::codex::RpcLaunch;
use tamma_providers::hub::CredentialSpec;
use tamma_providers::sandbox::McpBypass;

#[test]
fn diagnostics_identify_the_configuration_without_displaying_private_values() {
    let value = "synthetic-private-fixture";
    let setting = CredentialSpec::Inline {
        value: value.into(),
    };
    assert_eq!(format!("{setting:?}"), "Inline([REDACTED])");
    let setting = CredentialSpec::Env {
        var: "EXAMPLE_NAME".into(),
    };
    assert_eq!(format!("{setting:?}"), "Env(EXAMPLE_NAME)");

    let server = McpServerSpec::new("documentation", "local-program")
        .arg(value)
        .env("EXAMPLE_NAME", value);
    let launch = RpcLaunch {
        program: "local-program".into(),
        args: vec!["--stdio".into()],
        env: [("EXAMPLE_NAME".into(), value.into())].into(),
        cwd: "fixture".into(),
        agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
    };
    for diagnostic in [format!("{server:?}"), format!("{launch:?}")] {
        assert!(diagnostic.contains("EXAMPLE_NAME"));
        assert!(diagnostic.contains("local-program"));
        assert!(!diagnostic.contains(value));
    }
    let bypass = McpBypass::new("local-program".into(), vec!["mcp".into()]).unwrap();
    let diagnostic = format!("{bypass:?}");
    assert!(diagnostic.contains("local-program"));
    assert!(diagnostic.contains("[REDACTED]"));
    assert!(!bypass.token.is_empty());
    assert!(!diagnostic.contains(&bypass.token));
}
