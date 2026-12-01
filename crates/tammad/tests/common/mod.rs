#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use serde_json::{json, Value};
use tamma_core::{CommandId, StateRoot};
use tammad::{Client, DaemonConfig, RunningDaemon};

pub const WAIT: Duration = Duration::from_secs(5);

/// A temporary state root. Unix socket paths are limited to ~104 bytes, so keep it short.
#[derive(Debug)]
pub struct Home {
    pub dir: tempfile::TempDir,
    pub root: StateRoot,
}

impl Home {
    pub fn new() -> Self {
        let dir = tempfile::Builder::new().prefix("td").tempdir().unwrap();
        let root = StateRoot::open(dir.path()).unwrap();
        Home { dir, root }
    }

    pub fn config(&self) -> DaemonConfig {
        let mut config = DaemonConfig::new(self.root.clone());
        // Fake Codex accounts share fixture sessions, never the developer's sessions.
        let mut ambient: Vec<_> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .filter(|(k, _)| !k.eq_ignore_ascii_case("CODEX_HOME"))
            .collect();
        ambient.push((
            "CODEX_HOME".into(),
            self.root.path().join("codex-home").display().to_string(),
        ));
        config.providers.ambient = tamma_providers::AmbientEnv::Fixed(ambient);
        config
    }

    pub async fn start(&self) -> RunningDaemon {
        tammad::start(self.config()).await.unwrap()
    }
}

pub async fn client(daemon: &RunningDaemon) -> Client {
    Client::connect_with_user_session(
        daemon.endpoint(),
        "test",
        tamma_core::UserSessionAuth::Capability {
            secret: daemon.user_session_secret().to_owned(),
        },
    )
    .await
    .unwrap()
}

pub fn submit_params(command_id: CommandId, events: Value) -> Value {
    json!({"command_id": command_id.to_string(), "events": events})
}

pub fn task_event(task_id: &str, workflow: &str) -> Value {
    json!({
        "type": "TASK.CREATE.COMPLETED",
        "payload": {"task_id": task_id, "workflow_id": workflow},
        "tags": [{"key": "workflowId", "value": workflow}],
    })
}
