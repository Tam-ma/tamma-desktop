//! Windows path spellings in the matcher, on a real run folder. Each spelling of a path in
//! the run reads as inside; each spelling Tamma can't place with certainty is outside or
//! asks. The string rules behind these are tested on every OS in `tamma_core::win_path` and
//! the matcher's `plat_path`.
#![allow(clippy::disallowed_types)]
#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use tamma_decide::matrix::{
    classify_call, classify_call_with_map, shipped_matrix, Classification, CommandMap,
    MatchContext, ShippedLevels, ToolCall,
};

struct Run {
    _tmp: tempfile::TempDir,
    /// `C:\…\run`, as Tamma's own canonical spelling gives it.
    wt: PathBuf,
    /// A folder next to the run.
    other: PathBuf,
    home: PathBuf,
}

impl Run {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let wt = base.join("run");
        let other = base.join("other");
        let home = base.join("home");
        for d in [wt.join("src"), wt.join(".git").join("hooks"), other.clone()] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(wt.join("src").join("a.rs"), "x").unwrap();
        std::fs::write(wt.join(".env"), "KEY=x").unwrap();
        std::fs::write(home.join(".ssh").join("id_rsa"), "k").unwrap();
        Self {
            _tmp: tmp,
            wt,
            other,
            home,
        }
    }

    fn ctx(&self) -> MatchContext {
        MatchContext::for_run(&self.wt)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_cwd(&self.wt)
            .with_home_dir(&self.home)
    }

    fn s(&self) -> String {
        self.wt.to_string_lossy().into_owned()
    }

    fn read(&self, path: &str) -> Classification {
        classify_call(
            shipped_matrix(),
            &self.ctx(),
            &ToolCall::Read { path: path.into() },
        )
    }

    fn edit(&self, path: &str) -> Classification {
        classify_call(
            shipped_matrix(),
            &self.ctx(),
            &ToolCall::Edit { path: path.into() },
        )
    }

    fn bash(&self, command: &str) -> Classification {
        classify_call_with_map(
            shipped_matrix(),
            &self.ctx(),
            &ToolCall::Bash {
                command: command.into(),
            },
            CommandMap::builtin_ref(),
            &ShippedLevels,
        )
    }
}

fn id(c: &Classification) -> (&str, u8) {
    (c.action_id.as_str(), c.level)
}

#[test]
fn every_spelling_of_a_run_file_is_inside() {
    let run = Run::new();
    let wt = run.s();
    let plain = run.read(&format!(r"{wt}\src\a.rs"));
    assert_eq!(plain.action_id, "fs.read", "{plain:?}");
    for spelling in [
        format!("{}/src/a.rs", wt.replace('\\', "/")),
        format!(r"{wt}\src/a.rs"),
        format!(r"{}\SRC\A.RS", wt.to_ascii_uppercase()),
        format!(r"{}\src\a.rs", wt.to_ascii_lowercase()),
        format!(r"\\?\{wt}\src\a.rs"),
        format!(r"{wt}\src\.\x\..\a.rs"),
        format!(r"{wt}\src\a.rs. "),
    ] {
        assert_eq!(id(&run.read(&spelling)), id(&plain), "{spelling}");
    }
}

#[test]
fn spellings_that_leave_or_cant_be_placed_are_outside() {
    let run = Run::new();
    let wt = run.s();
    let inside = run.read(&format!(r"{wt}\src\a.rs")).level;
    let drive = &wt[..2];
    let rest = &wt[3..];
    for spelling in [
        // `..` out of the run.
        format!(r"{wt}\..\other\x.txt"),
        format!(r"{wt}\..\home\.ssh\id_rsa"),
        // Nothing is normalized after `\\?\`: `..` there is not placed.
        format!(r"\\?\{wt}\..\run\src\a.rs"),
        format!(r"\\?\{wt}/src/a.rs"),
        // Another name for the drive, a device path, a drive-relative and a rooted path.
        format!(r"\\localhost\{}$\{rest}\src\a.rs", &drive[..1]),
        format!(r"\\.\{wt}\src\a.rs"),
        format!(r"{drive}{rest}\src\a.rs"),
        format!(r"\{rest}\src\a.rs"),
        // A stream is never a plain file in the run.
        format!(r"{wt}\src\a.rs:hidden"),
        // A folder name ending in a dot.
        format!(r"{wt}\src.\a.rs"),
    ] {
        let c = run.read(&spelling);
        assert!(c.level > inside, "{spelling}: {c:?}");
    }
    let other = run.read(&format!(r"{}\x.txt", run.other.display()));
    assert_ne!(other.action_id, "fs.read");
}

#[test]
fn secrets_and_protected_folders_match_in_every_spelling() {
    let run = Run::new();
    let wt = run.s();
    let env = run.read(&format!(r"{wt}\.env"));
    assert_eq!(env.action_id, "fs.read.secrets");
    for spelling in [
        format!(r"{wt}\.ENV"),
        format!(r"{wt}\.env."),
        format!(r"{wt}\.env  "),
        format!(r"{wt}\.env:stream"),
        format!(r"{wt}\.env::$DATA"),
        format!(r"{wt}\src\..\.env"),
        format!(r"\\?\{wt}\.env"),
    ] {
        let c = run.read(&spelling);
        assert!(c.level >= env.level, "{spelling}: {c:?}");
    }
    let hooks = run.edit(&format!(r"{wt}\.git\hooks\pre-commit"));
    assert_eq!(hooks.action_id, "fs.write.git_hooks");
    for spelling in [
        format!(r"{wt}\.GIT\Hooks\pre-commit"),
        format!(r"{wt}/.git/hooks/pre-commit"),
        format!(r"{wt}\.git\hooks\pre-commit."),
    ] {
        let c = run.edit(&spelling);
        assert!(c.level >= hooks.level, "{spelling}: {c:?}");
    }
    // `.git`'s 8.3 name, when the volume makes one.
    if let Some(short) = std::fs::read_dir(&run.wt)
        .unwrap()
        .flatten()
        .find(|e| e.file_name() == ".git")
        .and_then(|_| short_name_of(&run.wt.join(".git")))
    {
        let c = run.edit(&format!(r"{wt}\{short}\hooks\pre-commit"));
        assert!(c.level >= hooks.level, "{short}: {c:?}");
    }
}

#[test]
fn ambiguous_spellings_keep_protected_classifications() {
    let run = Run::new();
    let wt = run.s();
    for path in [
        format!(r"{wt}\.claude\settings.json:stream"),
        format!(r"{wt}\.codex\config.toml:stream"),
        format!(r"{wt}\.cursor\hooks.json:stream"),
        format!(r"{wt}\.tamma\settings.json:stream"),
    ] {
        assert_eq!(
            id(&run.edit(&path)),
            ("fs.write.agent_permissions", 101),
            "{path}"
        );
    }
    for path in [
        "/c/run/server.pem.".to_owned(),
        "/c/run/server.key:stream".to_owned(),
        format!(r"{wt}\server.pem.:$DATA"),
        r"C:server.pem:stream".to_owned(),
    ] {
        assert_eq!(id(&run.read(&path)), ("fs.read.secrets", 101), "{path}");
    }
}

#[test]
fn windows_shell_reads_both_spellings_of_ambiguous_destinations() {
    let run = Run::new();
    let state = run.other.join("state");
    std::fs::create_dir(&state).unwrap();
    let ctx = run.ctx().with_state_root(&state);
    let classify = |command| {
        classify_call_with_map(
            shipped_matrix(),
            &ctx,
            &ToolCall::Bash { command },
            CommandMap::builtin_ref(),
            &ShippedLevels,
        )
    };
    let command = format!(r#"echo data > "\\?\{}\file.txt""#, state.display());
    assert_eq!(id(&classify(command)), ("fs.write.agent_permissions", 101));

    for path in [r"..\@outside", r"..\..\@outside"] {
        let result = classify(format!("echo data > {path}"));
        assert_eq!(id(&result), ("fs.write.outside", 101), "{path}: {result:?}");
    }
}

#[test]
fn shell_paths_are_read_both_ways() {
    let run = Run::new();
    let wt = run.s();
    let fwd = wt.replace('\\', "/");
    // Quoted or with `/`, a run file is a plain read.
    for cmd in [
        format!("cat '{wt}\\src\\a.rs'"),
        format!("cat \"{wt}\\src\\a.rs\""),
        format!("cat {fwd}/src/a.rs"),
        format!("cat {}/SRC/a.rs", fwd.to_ascii_lowercase()),
    ] {
        let c = run.bash(&cmd);
        assert!(c.level <= 75, "{cmd}: {c:?}");
    }
    // Unquoted, Git Bash reads `C:x`: it is not placed, so it asks.
    let c = run.bash(&format!("cat {wt}\\src\\a.rs"));
    assert!(c.level > 75, "{c:?}");
    // A write through `..` or a stream, and a secret behind a stream, are never in the run.
    for cmd in [
        format!("echo x > '{wt}\\..\\other\\x'"),
        format!("echo x > '{wt}\\src\\a.rs:hidden'"),
        format!("echo x > '\\\\?\\{wt}\\..\\other\\x'"),
        format!("cat '{wt}\\.env:x'"),
        format!("cat {wt}\\.env"),
    ] {
        let c = run.bash(&cmd);
        assert!(c.level > 75, "{cmd}: {c:?}");
    }
    // Git for Windows takes a drive path as a folder, not a host.
    for cmd in [
        format!("git fetch '{}' main", run.other.display()),
        format!(
            "git fetch {} main",
            run.other.to_string_lossy().replace('\\', "/")
        ),
    ] {
        let c = run.bash(&cmd);
        assert!(c.level > 75, "{cmd}: {c:?}");
    }
}

/// The 8.3 name of `path`, if the volume made one (`dir /x`).
fn short_name_of(path: &std::path::Path) -> Option<String> {
    let parent = path.parent()?;
    let out = std::process::Command::new("cmd")
        .args(["/c", "dir", "/a", "/x"])
        .current_dir(parent)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let name = path.file_name()?.to_str()?;
    text.lines().find_map(|l| {
        let mut words = l.split_whitespace().rev();
        (words.next()? == name)
            .then(|| words.next().map(str::to_owned))
            .flatten()
            .filter(|s| s.contains('~'))
    })
}
