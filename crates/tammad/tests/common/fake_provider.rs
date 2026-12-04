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
    script: Value,
    reviewer: &str,
) {
    register_with_models(
        client,
        dir,
        script,
        reviewer,
        &["fixture-model"],
        &["fixture-model"],
    )
    .await;
    rank_project(
        client,
        project,
        json!([{"instance_id":"fixture","model":"fixture-model"},{"instance_id":"fixture-reviewer","model":"fixture-model"}]),
    )
    .await;
}

/// The person ranked `entries` for every kind of work in `project` (one chain per routing
/// role, scoped to the project, saved in one change).
pub async fn rank_project(client: &mut Client, project: &str, entries: Value) {
    let mut chains: Vec<Value> = tamma_providers::roles::WORK_ROLES
        .iter()
        .flat_map(|w| w.routing_roles.iter())
        .map(|role| {
            json!({"id": format!("fixture-{project}-{role}"), "scope": {"project": project, "role": role},
                   "entries": entries})
        })
        .collect();
    let first = chains.remove(0);
    client
        .call(
            "provider.routing.chain.set",
            json!({"chain": first, "additional_chains": chains}),
        )
        .await
        .unwrap();
}

pub async fn register_with_models(
    client: &mut Client,
    dir: &Path,
    mut script: Value,
    reviewer: &str,
    author_models: &[&str],
    reviewer_models: &[&str],
) {
    let mut documents = json!({});
    for key in DocumentTypeKey::ALL {
        documents[key.wire()] = valid_example(*key);
    }
    script["documents"] = documents;
    std::fs::write(dir.join("script.json"), script.to_string()).unwrap();
    for (id, driver, models) in [
        ("fixture", "claude", author_models),
        ("fixture-reviewer", reviewer, reviewer_models),
    ] {
        let binary = executable(dir, id);
        let mut config = json!({"binary": binary});
        if driver == "codex" {
            config["transport"] = json!("app_server");
        }
        client
            .call(
                "provider.account.register",
                json!({
                    "instance_id": id,
                    "account_home": "isolated",
                    "driver": driver,
                    "models": models,
                    "config": config,
                }),
            )
            .await
            .unwrap();
    }
}

pub fn calls(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join("calls.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}

/// Where the fake programs go: beside the test's Tamma folder `dir`, never inside it (Tamma
/// doesn't run programs from its own folder). A `home` file there names `dir`, where the
/// programs read their rules and log their calls. Removed with the test's `Home`.
pub fn tools_dir(dir: &Path) -> PathBuf {
    let mut name = dir.file_name().unwrap_or_default().to_os_string();
    name.push("-tools");
    let tools = dir.with_file_name(name);
    std::fs::create_dir_all(&tools).unwrap();
    std::fs::write(tools.join("home"), dir.display().to_string()).unwrap();
    tools
}

#[cfg(unix)]
fn executable(dir: &Path, id: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let binary = tools_dir(dir).join(id);
    std::fs::write(&binary, include_str!("fake_provider.py")).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    binary
}

#[cfg(windows)]
fn executable(dir: &Path, id: &str) -> PathBuf {
    // Use an executable so Windows preserves provider arguments without cmd.exe parsing.
    let dir = &tools_dir(dir);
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
