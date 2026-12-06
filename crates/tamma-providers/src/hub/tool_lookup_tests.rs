//! Finding tools started from the Dock: a Claude account with a folder of its own
//! (`CLAUDE_CONFIG_DIR`, such as `~/.claude-work`) is found and checked without `~/.claude`
//! existing, and nothing is written to either folder. A tool not found logs where Tamma looked.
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
    let temp = tempfile::tempdir_in(tamma_core::tool_path::neutral_temp_root().unwrap()).unwrap();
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

/// Captures what this thread logs while `f` runs, as JSON lines. One subscriber for the whole
/// process (call sites decide once whether anyone listens, so a per-test subscriber races with
/// other tests), writing each thread's lines to that thread's own buffer.
fn logged(f: impl FnOnce()) -> Vec<serde_json::Value> {
    thread_local! {
        static LINES: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    #[derive(Debug)]
    struct ThisThread;
    impl std::io::Write for ThisThread {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            LINES.with(|l| l.borrow_mut().extend_from_slice(b));
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(|| ThisThread)
            .finish();
        tracing::subscriber::set_global_default(subscriber).unwrap();
    });
    LINES.with(|l| l.borrow_mut().clear());
    f();
    let text = LINES.with(|l| String::from_utf8(std::mem::take(&mut *l.borrow_mut())).unwrap());
    text.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The `provider lookup` entries in `lines`, as (driver, outcome, places tried).
fn lookups(lines: &[serde_json::Value]) -> Vec<(String, String, Vec<serde_json::Value>)> {
    lines
        .iter()
        .filter(|l| l["fields"]["message"] == "provider lookup")
        .map(|l| {
            let f = &l["fields"];
            let tried = serde_json::from_str(f["tried"].as_str().unwrap()).unwrap();
            (
                f["driver"].as_str().unwrap().to_owned(),
                f["outcome"].as_str().unwrap().to_owned(),
                tried,
            )
        })
        .collect()
}

/// A tool not found: the app gets a short message and no list of folders; the log gets one
/// entry with every place tried and what was there.
#[test]
fn a_tool_not_found_logs_where_tamma_looked() {
    let temp = tempfile::tempdir_in(tamma_core::tool_path::neutral_temp_root().unwrap()).unwrap();
    let home = temp.path().canonicalize().unwrap();
    std::fs::create_dir_all(home.join(".local/bin")).unwrap();
    let hub = hub_with_home(&home, "/usr/bin:/bin:relative/bin");
    let mut missing = Value::Null;
    let lines = logged(|| {
        missing = hub
            .detect(serde_json::from_value(json!({"driver": "codex"})).unwrap())
            .unwrap();
    });
    assert_eq!(missing["installed"], json!(false));
    assert!(missing.get("searched").is_none(), "{missing}");
    assert!(missing["auth_detail"]
        .as_str()
        .unwrap()
        .contains("not found"));
    let entries = lookups(&lines);
    assert_eq!(entries.len(), 1, "one entry per detection: {lines:?}");
    let (driver, outcome, tried) = &entries[0];
    assert_eq!(driver, "codex");
    assert_eq!(outcome, "not found");
    let result_for = |dir: &str| {
        tried
            .iter()
            .find(|t| t["path"] == dir)
            .unwrap_or_else(|| panic!("{dir} not in {tried:?}"))["result"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(result_for("/usr/bin"), "not found");
    assert_eq!(
        result_for(&home.join(".local/bin").display().to_string()),
        "not found"
    );
    assert_eq!(
        result_for(&home.join(".npm-global/bin").display().to_string()),
        "folder missing"
    );
    assert!(result_for("relative/bin").starts_with("skipped"));
    assert!(tried.iter().all(|t| t["program"] == "codex"));
}

/// A tool found: the log names where, and that `--version` ran.
#[test]
fn a_tool_found_logs_where_and_that_it_ran() {
    let temp = tempfile::tempdir_in(tamma_core::tool_path::neutral_temp_root().unwrap()).unwrap();
    let home = temp.path().canonicalize().unwrap();
    let claude = fake_claude(&home.join(".local/bin"));
    let hub = hub_with_home(&home, "/usr/bin:/bin");
    let lines = logged(|| {
        hub.detect(serde_json::from_value(json!({"driver": "claude"})).unwrap())
            .unwrap();
    });
    let entries = lookups(&lines);
    assert_eq!(entries.len(), 1, "{lines:?}");
    let (driver, outcome, tried) = &entries[0];
    assert_eq!(driver, "claudeAgent");
    assert_eq!(outcome, "found; version 2.3.4");
    let last = tried.last().unwrap();
    assert_eq!(last["path"], json!(claude.display().to_string()));
    assert_eq!(last["result"], "found");
    assert!(tried[..tried.len() - 1]
        .iter()
        .all(|t| t["result"] != "found"));
}

/// "Choose the file…" saves only a program Tamma could also have found: absolute, and one it
/// can start. The choice is kept in Tamma's own account list, never in a project.
#[test]
fn a_chosen_file_is_checked_like_one_found_by_name() {
    let temp = tempfile::tempdir_in(tamma_core::tool_path::neutral_temp_root().unwrap()).unwrap();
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

/// Adding an account checks its program the same way as choosing one later: never a
/// PowerShell script, a relative path, a network share, a drive-relative path, or a program in
/// Tamma's own folder (`~/.tamma`, its worktrees), even by a link.
#[test]
fn adding_an_account_checks_its_program_like_choosing_one() {
    let temp = tempfile::tempdir_in(tamma_core::tool_path::neutral_temp_root().unwrap()).unwrap();
    let home = temp.path().canonicalize().unwrap();
    let hub = hub_with_home(&home, "/usr/bin:/bin");
    let register = |id: &str, binary: &str| {
        hub.register(
            serde_json::from_value(json!({
                "instance_id": id, "driver": "claude", "account_home": "isolated",
                "config": {"binary": binary}
            }))
            .unwrap(),
        )
    };
    let script = home.join("tools").join("claude.ps1");
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    std::fs::write(&script, "Write-Output hi").unwrap();
    let in_tamma = fake_claude(&home.join(".tamma").join("worktrees").join("w1"));
    let linked = home.join("tools").join("linked-claude");
    std::os::unix::fs::symlink(&in_tamma, &linked).unwrap();
    for (n, bad) in [
        script.display().to_string(),
        "bin/claude".to_owned(),
        "./claude".to_owned(),
        r"\\host\share\claude.exe".to_owned(),
        "//host/share/claude".to_owned(),
        "C:claude.exe".to_owned(),
        in_tamma.display().to_string(),
        linked.display().to_string(),
        "~/.tamma/worktrees/w1/claude".to_owned(),
    ]
    .iter()
    .enumerate()
    {
        let err = register(&format!("bad-{n}"), bad).unwrap_err();
        assert_eq!(
            err.code,
            tamma_core::ErrorCode::InvalidParams,
            "{bad}: {err:?}"
        );
        let listed = hub.list(true).to_string();
        assert!(!listed.contains(&format!("\"bad-{n}\"")), "{bad}");
    }
    // The same checks when it is chosen later.
    register("claude", "claude").unwrap();
    for bad in [script.display().to_string(), in_tamma.display().to_string()] {
        let changed = hub.update(
            serde_json::from_value(json!({"instance_id": "claude", "binary": bad})).unwrap(),
        );
        assert!(changed.is_err(), "{bad}");
    }
    // A program installed elsewhere is fine, by path or by `~`.
    let installed = fake_claude(&home.join(".local").join("bin"));
    register("by-path", &installed.display().to_string()).unwrap();
    register("by-home", "~/.local/bin/claude").unwrap();
}
