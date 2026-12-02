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
        let home = Home { dir, root };
        home.seed_finished_tutorial();
        home
    }

    /// A home whose person has not finished the automation tutorial yet.
    pub fn before_tutorial() -> Self {
        let dir = tempfile::Builder::new().prefix("td").tempdir().unwrap();
        let root = StateRoot::open(dir.path()).unwrap();
        Home { dir, root }
    }

    /// Records the automation tutorial as finished, so automation follows the level the test
    /// sets (most tests are about what runs). The workflow database's migrations create every
    /// other table on first start.
    pub fn seed_finished_tutorial(&self) {
        tamma_workflows::tutorial::testing::seed_finished(&self.root.path().join("workflows"))
            .unwrap();
    }

    pub fn config(&self) -> DaemonConfig {
        let mut config = DaemonConfig::new(self.root.clone());
        // Fake accounts share fixture folders, never the developer's own ones.
        let mut ambient: Vec<_> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .filter(|(k, _)| {
                !k.eq_ignore_ascii_case("HOME") && !k.eq_ignore_ascii_case("USERPROFILE")
            })
            .collect();
        let home = self.root.path().join("home").display().to_string();
        ambient.push(("HOME".into(), home.clone()));
        ambient.push(("USERPROFILE".into(), home));
        config.providers.ambient = tamma_providers::AmbientEnv::Fixed(ambient);
        // Tests never touch the real system keychain.
        config.providers.env_secrets =
            std::sync::Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default());
        config.providers.sign_in_keychain =
            std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems);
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

/// Ranks these accounts (`(instance_id, model)`, best first) for every kind of work, as the
/// person does once on the Roles page. Work refuses to start until then.
pub async fn rank_every_role(client: &mut Client, entries: &[(&str, &str)]) {
    let entries: Vec<Value> = entries
        .iter()
        .map(|(id, model)| json!({"instance_id": id, "model": model}))
        .collect();
    let roles: Vec<Value> = tamma_providers::roles::WORK_ROLES
        .iter()
        .map(|w| json!({"role": w.id, "entries": entries}))
        .collect();
    client
        .call("provider.roles.set", json!({"roles": roles}))
        .await
        .unwrap();
}
