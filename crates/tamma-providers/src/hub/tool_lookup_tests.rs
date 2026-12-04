//! Finding tools started from the Dock: a Claude account with a folder of its own
//! (`CLAUDE_CONFIG_DIR`, such as `~/.claude-work`) is found and checked without `~/.claude`
//! existing, and nothing is written to either folder. A tool not found says where Tamma looked.
use super::*;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn fake_claude(dir: &Path) -> PathBuf {
    let bin = dir.join("claude");
    std::fs::create_dir_all(dir).unwrap();
    // Answers only `--version` and `auth status`; writes nothing anywhere.
    std::fs::write(
        &bin,
        "#!/bin/sh\n[ \"$1\" = --version ] && { echo '2.3.4 (Claude Code)'; exit 0; }\n[ \"$1\" = auth ] && { echo '{\"loggedIn\":true}'; exit 0; }\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    bin
}

fn hub_with_home(home: &Path, path: &str) -> Arc<ProviderHub> {
    let mut config = HubConfig::new(home.join(".tamma/providers"));
    config.ambient = AmbientEnv::Fixed(vec![
        ("HOME".into(), home.display().to_string()),
        ("PATH".into(), path.to_owned()),
    ]);
    Arc::new(
        ProviderHub::open(
            config,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    )
}

/// Every file under `dir`, relative to it.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(p.strip_prefix(dir).unwrap().to_path_buf());
            }
        }
    }
    out.sort();
    out
}

#[test]
fn claude_with_its_own_config_folder_works_without_dot_claude() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    // Claude Code's own installer location, with launchd's bare PATH.
    fake_claude(&home.join(".local/bin"));
    let work = home.join(".claude-work");
    std::fs::create_dir_all(&work).unwrap();
    let hub = hub_with_home(&home, "/usr/bin:/bin:/usr/sbin:/sbin");

    // The computer's own account and a second login, side by side.
    for (id, account_home) in [
        ("claude", json!("system")),
        ("claude-work", json!({"custom": "~/.claude-work"})),
    ] {
        hub.register(
            serde_json::from_value(json!({
                "instance_id": id, "driver": "claude", "account_home": account_home
            }))
            .unwrap(),
        )
        .unwrap();
        let found = hub
            .detect(serde_json::from_value(json!({"instance_id": id})).unwrap())
            .unwrap();
        assert_eq!(found["installed"], json!(true), "{id}: {found}");
        assert_eq!(
            found["binary_path"],
            json!(home.join(".local/bin/claude").display().to_string()),
            "{id}"
        );
        assert!(found.get("searched").is_none(), "{id}");
    }
    let bare = hub
        .detect(serde_json::from_value(json!({"driver": "claude"})).unwrap())
        .unwrap();
    assert_eq!(bare["installed"], json!(true));

    // Nothing created `~/.claude`, and nothing was written into the account's own folder.
    assert!(!home.join(".claude").exists());
    assert_eq!(files_under(&work), Vec::<PathBuf>::new());
}

#[test]
fn a_tool_not_found_says_where_tamma_looked() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let hub = hub_with_home(&home, "/usr/bin:/bin");
    let missing = hub
        .detect(serde_json::from_value(json!({"driver": "codex"})).unwrap())
        .unwrap();
    assert_eq!(missing["installed"], json!(false));
    let searched: Vec<String> = serde_json::from_value(missing["searched"].clone()).unwrap();
    for want in [
        "/usr/bin".to_owned(),
        "/bin".to_owned(),
        "/opt/homebrew/bin".to_owned(),
        home.join(".local/bin").display().to_string(),
        home.join(".npm-global/bin").display().to_string(),
    ] {
        assert!(searched.contains(&want), "{want} not in {searched:?}");
    }
    assert!(missing["auth_detail"]
        .as_str()
        .unwrap()
        .contains("not found"));
}

/// "Choose the file…" saves only a program Tamma could also have found: absolute, and one it
/// can start. The choice is kept in Tamma's own account list, never in a project.
#[test]
fn a_chosen_file_is_checked_like_one_found_by_name() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let hub = hub_with_home(&home, "/usr/bin:/bin");
    hub.register(
        serde_json::from_value(json!({"instance_id": "claude", "driver": "claude"})).unwrap(),
    )
    .unwrap();
    let update = |binary: &str| {
        hub.update(
            serde_json::from_value(json!({"instance_id": "claude", "binary": binary})).unwrap(),
        )
    };
    let not_runnable = home.join("notes.txt");
    std::fs::write(&not_runnable, "not a program").unwrap();
    for bad in [
        not_runnable.display().to_string(),
        home.join("missing/claude").display().to_string(),
        "bin/claude".to_owned(),
    ] {
        assert!(update(&bad).is_err(), "{bad}");
    }
    // A program elsewhere, and a name to look up, are kept.
    let chosen = fake_claude(&home.join("odd place"));
    update(&chosen.display().to_string()).unwrap();
    update("claude").unwrap();
    // An empty value clears the choice.
    update("").unwrap();
}
