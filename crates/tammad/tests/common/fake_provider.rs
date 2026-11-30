//! Reusable executable provider for daemon integration tests.
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tamma_workflows::documents::{examples::valid_example, DocumentTypeKey};
use tammad::Client;

pub async fn register(client: &mut Client, dir: &Path, rules: Value) {
    register_pair(client, dir, "example", json!({"rules":rules}), "claude").await;
}

pub async fn register_pair(
    client: &mut Client,
    dir: &Path,
    project: &str,
    mut script: Value,
    reviewer: &str,
) {
    let mut documents = json!({});
    for key in DocumentTypeKey::ALL {
        documents[key.wire()] = valid_example(*key);
    }
    script["documents"] = documents;
    std::fs::write(dir.join("script.json"), script.to_string()).unwrap();
    for id in ["fixture", "fixture-reviewer"] {
        let binary = executable(dir, id);
        let driver = if id == "fixture" { "claude" } else { reviewer };
        let mut config = json!({"binary":binary});
        if driver == "codex" {
            config["transport"] = json!("app_server");
        }
        client.call("provider.account.register",json!({"instance_id":id,"account_home":"isolated","driver":driver,"models":["fixture-model"],"config":config})).await.unwrap();
    }
    client.call("provider.routing.chain.set",json!({"chain":{"id":"fixture-chain","scope":{"project":project},"entries":[{"instance_id":"fixture","model":"fixture-model"},{"instance_id":"fixture-reviewer","model":"fixture-model"}]}})).await.unwrap();
}

pub fn calls(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join("calls.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}

#[cfg(unix)]
fn executable(dir: &Path, id: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let binary = dir.join(id);
    std::fs::write(&binary, include_str!("fake_provider.py")).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    binary
}

#[cfg(windows)]
fn executable(dir: &Path, id: &str) -> PathBuf {
    // Use an executable so Windows preserves provider arguments without cmd.exe parsing.
    let binary = dir.join(id).with_extension("exe");
    let launcher = dir.join("launcher.exe");
    if !launcher.exists() {
        let source = dir.join("launcher.rs");
        std::fs::write(
            &source,
            r#"fn main() {
            let script = std::env::current_exe().unwrap().with_extension("py");
            let status = std::process::Command::new("python").arg(script)
                .args(std::env::args_os().skip(1)).status().unwrap();
            std::process::exit(status.code().unwrap_or(1));
        }"#,
        )
        .unwrap();
        assert!(std::process::Command::new("rustc")
            .arg(source)
            .arg("-o")
            .arg(&launcher)
            .status()
            .unwrap()
            .success());
    }
    std::fs::copy(launcher, &binary).unwrap();
    std::fs::write(
        binary.with_extension("py"),
        include_str!("fake_provider.py"),
    )
    .unwrap();
    binary
}
