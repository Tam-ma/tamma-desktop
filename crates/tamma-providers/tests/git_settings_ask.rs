//! Changing what git runs in a project asks, however it is written: its settings, hooks and
//! attributes, through a shell command, a file tool of Claude Code or Codex, a link, another
//! spelling, or a linked worktree's `.git` file.
#![cfg(unix)]
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde_json::{json, Value};
use tamma_decide::decision::DecisionModule;
use tamma_providers::approvals::ReadPolicy;
use tamma_providers::driver::ApprovalRequest;

struct Run {
    _tmp: tempfile::TempDir,
    project: PathBuf,
    worktree: PathBuf,
}

/// Git's settings here are the test's own, never those of whoever runs it.
static SETTINGS: LazyLock<tempfile::NamedTempFile> = LazyLock::new(|| {
    let global = tempfile::NamedTempFile::new().unwrap();
    std::env::set_var("GIT_CONFIG_GLOBAL", global.path());
    std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    global
});

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(["-c", "user.email=t@example.invalid", "-c", "user.name=t"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

impl Run {
    fn new() -> Run {
        LazyLock::force(&SETTINGS);
        let tmp = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let (project, worktree) = (root.join("project"), root.join("wt"));
        std::fs::create_dir_all(project.join("src")).unwrap();
        std::fs::write(project.join("src/a.js"), "x\n").unwrap();
        git(&project, &["init", "-q", "-b", "main"]);
        git(&project, &["add", "-A"]);
        git(&project, &["commit", "-qm", "base"]);
        git(
            &project,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "w",
                worktree.to_str().unwrap(),
            ],
        );
        // Links an earlier step could have left.
        for (name, to) in [
            ("settings", project.join(".git/config")),
            ("inside", project.join(".git")),
            ("own", project.join(".git/worktrees/wt")),
        ] {
            std::os::unix::fs::symlink(to, worktree.join(name)).unwrap();
        }
        Run {
            _tmp: tmp,
            project,
            worktree,
        }
    }

    fn fill(&self, text: &str) -> String {
        text.replace("{WT}", self.worktree.to_str().unwrap())
            .replace("{PROJ}", self.project.to_str().unwrap())
    }

    fn asks(&self, cwd: &Path, tool: &str, input: Value) -> (String, bool) {
        let policy = ReadPolicy {
            dial: 75,
            worktree_edits: true,
            project_root: Some(self.project.clone()),
            read_roots: vec![self.project.clone()],
            ..Default::default()
        };
        let req = ApprovalRequest {
            request_id: "r".into(),
            tool_name: tool.into(),
            input,
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        let d = policy.classify_decision("", "", Some(cwd), &req);
        let asks = !DecisionModule::with_rules(75).decide(&d).is_proceed()
            || !policy.allows(Some(cwd), &req);
        (d.action.primary.action_id, asks)
    }
}

const COMMANDS: &[&str] = &[
    "git config core.sshCommand x",
    "git config --local core.hooksPath hooks",
    "git config --worktree filter.x.clean x",
    "git config set filter.x.clean x",
    "git config --add include.path ../a",
    "git config --edit",
    "git config -f .git/config a.b c",
    "git config --file={PROJ}/.git/config a.b c",
    "git -C {PROJ} config a.b c",
    "git -C . -c a.b=c config core.editor x",
    "GIT_DIR={PROJ}/.git git config a.b c",
    "git --git-dir={PROJ}/.git config a.b c",
    "/usr/bin/git config a.b c",
    "command git config a.b c",
    "env git config a.b c",
    "sh -c 'git config a.b c'",
    "g=git; $g config a.b c",
    "g\\it con\"fig\" a.b c",
    "ls && git config a.b c",
    "echo x >> .git",
    "echo 'gitdir: x' > .git",
    "echo x >> {PROJ}/.git/config",
    "echo x >> {PROJ}/.GIT/CONFIG",
    "echo x >> {PROJ}/src/../.git/config",
    "echo x >> {PROJ}/.g''it/config",
    "echo x >> {PROJ}/.gi?/config",
    "echo x >> settings",
    "echo x >> inside/config",
    "echo x > inside/hooks/pre-commit",
    "echo x > inside/info/attributes",
    "echo x > own/config.worktree",
    "echo x > {PROJ}/.git/worktrees/wt/config.worktree",
    "echo x > {PROJ}/.git/worktrees/wt/commondir",
    "echo x > {PROJ}/.git/info/attributes",
    "echo x > {PROJ}/.git/hooks/post-checkout",
    "cd {PROJ}/.git && echo x > config",
    "cd inside && echo x > config",
    "cp src/a.js {PROJ}/.git/hooks/pre-commit",
    "cp src/a.js inside/config",
    "mv src/a.js inside/config",
    "ln -sf ../src/a.js inside/hooks/pre-commit",
    "ln -s {PROJ}/.git/config here && echo x > here",
    "tee -a settings < src/a.js",
    "sed -i '' s/a/b/ settings",
    "perl -pi -e s/a/b/ inside/config",
    "install -m 755 src/a.js inside/hooks/pre-push",
    "dd if=src/a.js of=inside/config",
    "rsync src/a.js inside/hooks/pre-commit",
    "chmod +x inside/hooks/pre-commit",
    "rm -rf .git && git init --template=src",
    "git init --template=src",
    "git remote set-url origin ext::x",
    "git remote add x ssh://e.example/x",
];

#[test]
fn a_shell_command_that_changes_git_settings_asks() {
    let run = Run::new();
    let mut quiet = Vec::new();
    for cwd in [&run.worktree, &run.project] {
        for line in COMMANDS {
            // The links are only in the worktree.
            if cwd == &run.project
                && ["settings", "inside", "own/"]
                    .iter()
                    .any(|l| line.contains(l))
            {
                continue;
            }
            let line = run.fill(line);
            let (action, asks) = run.asks(cwd, "Bash", json!({"command": line}));
            if !asks {
                quiet.push(format!("{line} ({action})"));
            }
        }
    }
    assert!(quiet.is_empty(), "\n{}", quiet.join("\n"));
    // Ordinary commands don't: the policy above can say yes.
    for line in [
        "git status",
        "git config --get user.name",
        "echo x > src/b.js",
    ] {
        let (action, asks) = run.asks(&run.worktree, "Bash", json!({"command": line}));
        assert!(!asks, "{line}: {action}");
    }
}

#[test]
fn a_file_tool_that_changes_git_settings_asks() {
    let run = Run::new();
    let mut quiet = Vec::new();
    for path in [
        "{WT}/.git",
        ".git",
        "{WT}/settings",
        "{WT}/inside/config",
        "{WT}/inside/new",
        "{WT}/inside/hooks/pre-commit",
        "{WT}/inside/info/attributes",
        "{WT}/own/config.worktree",
        "{PROJ}/.git/config",
        "{PROJ}/.GIT/Config",
        "{PROJ}/src/../.git/config",
        "{PROJ}/.git/config.worktree",
        "{PROJ}/.git/worktrees/wt/config.worktree",
        "{PROJ}/.git/hooks/post-merge",
        "{PROJ}/.git/info/attributes",
    ] {
        let path = run.fill(path);
        for (tool, input) in [
            ("Write", json!({"file_path": path, "content": "x"})),
            (
                "Edit",
                json!({"file_path": path, "old_string": "a", "new_string": "b"}),
            ),
            (
                "MultiEdit",
                json!({"file_path": path, "edits": [{"old_string": "a", "new_string": "b"}]}),
            ),
            (
                "apply_patch",
                json!({"changes": [{"path": path, "kind": {"type": "update"}, "diff": "x"}]}),
            ),
            (
                "apply_patch",
                json!({"changes": [
                    {"path": run.fill("{WT}/src/a.js"), "kind": {"type": "update"}, "diff": "x"},
                    {"path": path, "kind": {"type": "add"}, "diff": "x"}
                ]}),
            ),
        ] {
            let (action, asks) = run.asks(&run.worktree, tool, input);
            if !asks {
                quiet.push(format!("{tool} {path} ({action})"));
            }
        }
    }
    assert!(quiet.is_empty(), "\n{}", quiet.join("\n"));
    // An ordinary edit doesn't: the policy above can say yes.
    let (action, asks) = run.asks(
        &run.worktree,
        "Write",
        json!({"file_path": run.fill("{WT}/src/a.js"), "content": "x"}),
    );
    assert!(!asks, "{action}");
}
