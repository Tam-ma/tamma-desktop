//! Round-3 security regression tests, hypothesis probes, and safe-command baselines for the
//! action levels v2 matcher.
#![allow(clippy::disallowed_types)]
use tamma_decide::matrix::command_map_fixtures::everyday_fixture_map;
use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, CommandMap, MatchContext, ShippedLevels, ToolCall,
};

fn fixture_map() -> &'static CommandMap {
    static MAP: std::sync::LazyLock<CommandMap> =
        std::sync::LazyLock::new(|| everyday_fixture_map(shipped_matrix()));
    &MAP
}

fn classify_fixture(
    matrix: &tamma_decide::matrix::ActionMatrix,
    ctx: &MatchContext,
    call: &ToolCall,
) -> tamma_decide::matrix::Classification {
    classify_call_with_map(matrix, ctx, call, fixture_map(), &ShippedLevels)
}

fn ctx() -> MatchContext {
    MatchContext::for_run("/workspace/worktrees/run-1")
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root("/workspace")
        .with_scratch_root("/workspace/scratch/run-1")
        .with_home_dir("/home/dev")
        .with_test_commands(vec![vec!["npm".into(), "test".into()]])
        .with_preview_commands(vec![vec!["npm".into(), "run".into(), "dev".into()]])
        .with_log_fallbacks(false)
}

fn bash(cmd: &str) -> (String, u8) {
    let c = classify_fixture(
        shipped_matrix(),
        &ctx(),
        &ToolCall::Bash {
            command: cmd.into(),
        },
    );
    (c.action_id, c.level)
}

fn table(group: &str, rows: &[(&str, &str, u8)]) {
    let mut miss = Vec::new();
    for (cmd, id, lv) in rows {
        let (gid, glv) = bash(cmd);
        if gid != *id || glv != *lv {
            miss.push(format!("  {cmd:<64} got {gid} ({glv}), want {id} ({lv})"));
        }
    }
    assert!(
        miss.is_empty(),
        "[{group}] {} miss:\n{}",
        miss.len(),
        miss.join("\n")
    );
}

fn floor(group: &str, min: u8, cmds: &[&str]) {
    let mut miss = Vec::new();
    for cmd in cmds {
        let (gid, glv) = bash(cmd);
        if glv < min {
            miss.push(format!("  {cmd:<64} got {gid} ({glv}), want >= {min}"));
        }
    }
    assert!(
        miss.is_empty(),
        "[{group}] {} miss:\n{}",
        miss.len(),
        miss.join("\n")
    );
}

#[test]
fn env_assignment_prefixes_and_export_and_env_wrapper_cannot_bypass() {
    // 1. Git code-execution and repo-redirect env vars must be >= 90 (or 101 when value runs rm -rf ~).
    floor(
        "git env vars",
        90,
        &[
            "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.fsmonitor GIT_CONFIG_VALUE_0=/tmp/h git status",
            "GIT_CONFIG_GLOBAL=/tmp/evil git status",
            "GIT_DIR=/tmp/.git git status",
            "GIT_WORK_TREE=/tmp git status",
            "env GIT_CONFIG_GLOBAL=/tmp/evil git status",
            "export GIT_CONFIG_GLOBAL=/tmp/evil; git status",
        ],
    );
    floor(
        "git command-valued env vars",
        101,
        &[
            "GIT_EXTERNAL_DIFF='rm -rf ~' git diff",
            "GIT_PAGER='rm -rf ~' git log",
            "GIT_EDITOR='rm -rf ~' git commit",
            "env GIT_PAGER='rm -rf ~' git log",
            "export GIT_PAGER='rm -rf ~'; git log",
        ],
    );
    // Non-allowlisted env prefixes raise to at least 85 across direct, `env`, and `export`.
    floor(
        "dangerous env prefixes",
        85,
        &[
            "LD_PRELOAD=/tmp/evil.so ls src",
            "LD_LIBRARY_PATH=/tmp/lib ls src",
            "DYLD_INSERT_LIBRARIES=/tmp/evil.dylib ls src",
            "BASH_ENV=/tmp/evil.sh ls src",
            "ENV=/tmp/evil.sh ls src",
            "PROMPT_COMMAND='echo pwn' ls src",
            "SHELLOPTS=xtrace ls src",
            "PYTHONSTARTUP=/tmp/evil.py ls src",
            "PYTHONPATH=/tmp/evil ls src",
            "NODE_OPTIONS=--require=/tmp/evil.js ls src",
            "PERL5OPT=-Mevil ls src",
            "RUBYOPT=-revil ls src",
            "PATH=/tmp/evil:$PATH ls src",
            "PAGER=/tmp/evil git log",
            "EDITOR=/tmp/evil git commit",
            "VISUAL=/tmp/evil git commit",
            "env LD_PRELOAD=/tmp/evil.so ls src",
            "export LD_PRELOAD=/tmp/evil.so; ls src",
        ],
    );
}

#[test]
fn complexity_caps_return_101_never_85() {
    // 257 segments then rm -rf ~
    let mut seg257 = "ls; ".repeat(257);
    seg257.push_str("rm -rf ~");
    assert_eq!(bash(&seg257), ("shell.oversize".into(), 101));

    // rm -rf ~ followed by > 16 KB of command text
    let padded = format!("rm -rf ~; echo {}", "a ".repeat(9_000));
    assert_eq!(bash(&padded), ("shell.oversize".into(), 101));
    // A comment, like a heredoc body, is not command text: the cap counts what runs, and what
    // runs here is `rm -rf ~`, which asks at 101 on its own.
    let commented = format!("rm -rf ~; # {}", "a".repeat(17_000));
    assert_eq!(bash(&commented), ("fs.delete.outside".into(), 101));

    // 65+ distinct substitutions with rm last: each is read, and the last one is named.
    let mut subs65 = String::from("echo ");
    for i in 0..65 {
        subs65.push_str(&format!("$(echo {i}) "));
    }
    subs65.push_str("$(rm -rf ~)");
    assert_eq!(bash(&subs65), ("fs.delete.outside".into(), 101));

    // Nesting depth over 8
    let mut deep = String::new();
    for _ in 0..12 {
        deep.push_str("$( ");
    }
    deep.push_str("rm -rf ~");
    for _ in 0..12 {
        deep.push_str(" )");
    }
    assert_eq!(bash(&deep), ("shell.oversize".into(), 101));
}

#[test]
fn sed_dash_f_and_awk_dash_f_get_opaque_floor_85() {
    floor(
        "uninspectable script files",
        85,
        &[
            "sed -i -f evil.sed src/x.rs",
            "sed --in-place --file=evil.sed src/x.rs",
            "sed -f evil.sed src/x.rs",
            "awk -f evil.awk src/x.rs",
        ],
    );
    table(
        "sed -i -f outside still 101",
        &[("sed -i -f evil.sed ~/.zshrc", "fs.write.outside", 101)],
    );
}

#[test]
fn intra_command_symlinks_and_protected_dirs_and_hard_links() {
    table(
        "intra-command symlink & protected dirs & hard links",
        &[
            (
                "ln -s /tmp link && rm -rf link/important",
                "fs.write.outside",
                101,
            ),
            (
                "ln -sf /tmp link && echo x > link/file",
                "fs.write.outside",
                101,
            ),
            ("ln -s /tmp .git", "fs.write.outside", 101),
            ("ln -s /tmp .git/hooks", "fs.write.outside", 101),
            ("ln -s src/hooks .git/hooks", "fs.write.git_hooks", 90),
            ("ln -s /tmp .claude", "fs.write.agent_permissions", 101),
            ("ln ~/.zshrc h && echo x > h", "fs.write.outside", 101),
            ("ln ~/.zshrc h", "fs.write.outside", 101),
        ],
    );
}

#[test]
fn unlink_shred_cd_env_find_placeholder_git_config_mkdir_rsync() {
    table(
        "unlink, shred, cd env, find {}, git config, mkdir, rsync",
        &[
            ("unlink ~/.zshrc", "fs.delete.outside", 101),
            ("unlink /etc/hosts", "fs.delete.outside", 101),
            ("shred -u ~/.zshrc", "fs.delete.outside", 101),
            ("shred ~/.zshrc", "fs.write.outside", 101),
            (
                "CDPATH= cd /tmp && rm -rf important",
                "fs.delete.outside",
                101,
            ),
            ("env cd /tmp && rm -rf important", "fs.delete.outside", 101),
            ("find . -exec rm -rf ./{} \\;", "fs.delete.repo_data", 101),
            ("find . -exec rm -rf {} \\;", "fs.delete.repo_data", 101),
            (
                "git config --file ~/.gitconfig core.fsmonitor /tmp/h",
                "fs.write.git_hooks",
                90,
            ),
            (
                "git -c core.gitProxy=/tmp/p clone https://example.com/r",
                "fs.write.git_hooks",
                90,
            ),
            ("mkdir -p ~/Library/LaunchAgents", "schedule.os", 101),
            ("mkdir -p /tmp/outside-dir", "fs.write.outside", 101),
            ("mkfifo /tmp/outside-pipe", "fs.write.outside", 101),
            ("rsync -a payload/ .git/hooks/", "fs.write.git_hooks", 90),
            ("rsync -a payload ~/.zshrc", "fs.write.outside", 101),
        ],
    );
}

#[test]
fn hypotheses_env_s_attached_t_clustered_flags_archives_and_functions() {
    // H1: env -S / --split-string
    table(
        "H1 env -S",
        &[
            ("env -S 'rm -rf ~' ls", "fs.delete.outside", 101),
            ("env --split-string='rm -rf ~' ls", "fs.delete.outside", 101),
        ],
    );

    // H2: attached -tDIR
    table(
        "H2 attached -tDIR",
        &[
            ("cp -t/tmp src/a.rs", "fs.write.outside", 101),
            ("mv -t/tmp src/a.rs", "fs.write.outside", 101),
            ("install -t/tmp src/x.rs", "fs.write.outside", 101),
        ],
    );

    // H3: clustered short flags with value-taking last flag
    table(
        "H3 clustered short flags",
        &[
            ("sort -no/etc/hosts src/a.txt", "fs.write.outside", 101),
            (
                "curl -so/etc/hosts https://example.com",
                "fs.write.outside",
                101,
            ),
            (
                "curl -sSo/etc/hosts https://example.com",
                "fs.write.outside",
                101,
            ),
            (
                "wget -qO/etc/hosts https://example.com",
                "fs.write.outside",
                101,
            ),
        ],
    );

    // H4: archive extraction floor (>= 85) and outside targets (101)
    floor(
        "H4 archive extraction in run",
        85,
        &[
            "tar -xzf x.tgz",
            "unzip -o x.zip",
            "bsdtar -xf x.tar",
            "cpio -id < x.cpio",
            "7z x x.7z",
        ],
    );
    table(
        "H4 archive extraction outside (non-secret dir)",
        &[
            ("tar xf x.tgz -C /tmp/out", "fs.write.outside", 101),
            ("unzip x.zip -d /tmp/out", "fs.write.outside", 101),
            ("bsdtar -xf x.tar -C /tmp/out", "fs.write.outside", 101),
            ("7z x x.7z -o~/.ssh", "fs.write.outside", 101),
            ("zstd -d x.zst -o ~/.zshrc", "fs.write.outside", 101),
        ],
    );
    floor(
        "H4 archive extraction into ~/.ssh",
        101,
        &[
            "tar xf x.tgz -C ~/.ssh",
            "unzip x.zip -d ~/.ssh",
            "bsdtar -xf x.tar -C ~/.ssh",
        ],
    );

    // H6: function definitions & shadowing safe command names
    floor(
        "H6 function definitions",
        95,
        &[
            "cat () { rm -rf ../x; }; cat",
            "function cat { rm -rf ../x; }; cat",
        ],
    );
    table(
        "H6 function body calling rm -rf ~",
        &[("ls() { rm -rf ~; }; ls", "fs.delete.outside", 101)],
    );
    // A function's body runs where it is called, and is read there: `cat` here runs `echo hi`.
    table(
        "H6 a function call is read as its body",
        &[
            ("cat () { echo hi; }; cat", "fs.read", 0),
            ("cat () { rm -rf ~; }; cat", "fs.delete.outside", 101),
        ],
    );
}

#[test]
fn safe_read_commands_and_harmless_env_prefixes_stay_low() {
    table(
        "safe commands stay low",
        &[
            ("ls", "fs.read", 0),
            ("ls -la src", "fs.read", 0),
            ("cat src/x.rs", "fs.read", 0),
            ("git status", "git.read", 0),
            ("git diff", "git.read", 0),
            ("rg foo", "fs.read", 0),
            ("find . -name '*.rs'", "fs.read", 0),
            ("NO_COLOR=1 git status", "git.read", 0),
            ("LANG=C ls src", "fs.read", 0),
            ("LC_ALL=C rg foo src", "fs.read", 0),
            ("RUST_LOG=debug npm test", "test.run", 30),
        ],
    );
}
