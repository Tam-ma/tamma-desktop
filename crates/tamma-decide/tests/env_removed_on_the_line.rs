//! A variable the shell inherits is gone for a command the line runs without it: `env -i`
//! clears every one, `env -u NAME` and `unset NAME` (in the shell itself, before the command)
//! clear that one. A rule that reads the variable reads what the command sees: here a
//! `GIT_CONFIG_GLOBAL` whose `insteadOf` points a remote outside the project.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::process::Command;

use tamma_decide::matrix::command_map_fixtures::everyday_fixture_map;
use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, CommandMap, InheritedEnv, MatchContext, ShippedLevels,
    ToolCall,
};

fn fixture_map() -> &'static CommandMap {
    static MAP: std::sync::LazyLock<CommandMap> =
        std::sync::LazyLock::new(|| everyday_fixture_map(shipped_matrix()));
    &MAP
}

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_AUTHOR_NAME", "Tamma Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Tamma Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

fn slashed(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

struct Layout {
    _tmp: tempfile::TempDir,
    run: std::path::PathBuf,
    proj: std::path::PathBuf,
    home: std::path::PathBuf,
    /// The git config that sends the `gl` remote outside the project.
    config: String,
}

fn layout() -> Layout {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let home = base.join("home");
    let proj = base.join("proj");
    let run = proj.join("worktrees/run-1");
    let outside = base.join("outside");
    for d in [&home, &run, &outside] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(run.join("README.md"), "ok\n").unwrap();
    git(&run, &["init", "-q", "-b", "main"]);
    git(&run, &["add", "README.md"]);
    git(&run, &["commit", "-q", "-m", "init"]);
    git(&run, &["remote", "add", "gl", "git@gitlab.com:x/y.git"]);
    let config = base.join("global.cfg");
    std::fs::write(
        &config,
        format!(
            "[url \"{}/\"]\n\tinsteadOf = git@gitlab.com:x/\n",
            slashed(&outside)
        ),
    )
    .unwrap();
    Layout {
        _tmp: tmp,
        run,
        proj,
        home,
        config: slashed(&config),
    }
}

fn level(l: &Layout, env: InheritedEnv, command: &str) -> u8 {
    let ctx = MatchContext::for_run(&l.run)
        .with_inherited_env(env)
        .with_project_root(&l.proj)
        .with_home_dir(&l.home)
        .with_log_fallbacks(false);
    classify_call_with_map(
        shipped_matrix(),
        &ctx,
        &ToolCall::Bash {
            command: command.to_owned(),
        },
        fixture_map(),
        &ShippedLevels,
    )
    .level
}

/// The level of each `git` part on the line, as the part-by-part pass reads it.
fn git_part_levels(l: &Layout, env: InheritedEnv, command: &str) -> Vec<u8> {
    let ctx = MatchContext::for_run(&l.run)
        .with_inherited_env(env)
        .with_project_root(&l.proj)
        .with_home_dir(&l.home)
        .with_log_fallbacks(false);
    classify_call_with_map(
        shipped_matrix(),
        &ctx,
        &ToolCall::Bash {
            command: command.to_owned(),
        },
        fixture_map(),
        &ShippedLevels,
    )
    .part_decisions
    .iter()
    .filter(|p| p.command == "git")
    .map(|p| p.level)
    .collect()
}

/// Each part of the line is read without what an earlier `unset` surely removed, as the whole
/// line is: a part read with the line's environment would raise the line again. A part repeated
/// on both sides of the `unset` is read once for each side.
#[test]
fn each_part_is_read_without_what_an_earlier_unset_removed() {
    let l = layout();
    let inherited = || InheritedEnv::from_vars([("GIT_CONFIG_GLOBAL", l.config.as_str())]);
    let after = git_part_levels(&l, inherited(), "unset GIT_CONFIG_GLOBAL; git fetch gl");
    assert_eq!(after.len(), 1);
    assert!(after[0] < 101, "{after:?}");
    let both = git_part_levels(
        &l,
        inherited(),
        "git fetch gl; unset GIT_CONFIG_GLOBAL; git fetch gl",
    );
    assert_eq!(both.len(), 2);
    assert_eq!(both[0], 101, "{both:?}");
    assert!(both[1] < 101, "{both:?}");
    // Controls: an `unset` that may not have run, or ran in another shell, removes nothing
    // from the part after it.
    for command in [
        "false || unset GIT_CONFIG_GLOBAL; git fetch gl",
        "( unset GIT_CONFIG_GLOBAL ); git fetch gl",
        "unset GIT_CONFIG_GLOBAL | git fetch gl",
        "unset GIT_CONFIG_GLOBAL & git fetch gl",
        "f() { unset GIT_CONFIG_GLOBAL; }; f; git fetch gl",
        "bash -c 'unset GIT_CONFIG_GLOBAL'; git fetch gl",
        "eval '(unset GIT_CONFIG_GLOBAL)'; git fetch gl",
        "eval \"eval '(unset GIT_CONFIG_GLOBAL)'\"; git fetch gl",
        "eval 'false || { unset GIT_CONFIG_GLOBAL; }'; git fetch gl",
        "false && eval 'unset GIT_CONFIG_GLOBAL'; git fetch gl",
        "false && eval 'true; unset GIT_CONFIG_GLOBAL'; git fetch gl",
        "source ./setup.sh; unset GIT_CONFIG_GLOBAL; git fetch gl",
        ". ./setup.sh; unset GIT_CONFIG_GLOBAL; git fetch gl",
        "eval \"$s\"; unset GIT_CONFIG_GLOBAL; git fetch gl",
        "shopt -s expand_aliases; alias unset=true; unset GIT_CONFIG_GLOBAL; git fetch gl",
        "trap 'true' EXIT; unset GIT_CONFIG_GLOBAL; git fetch gl",
    ] {
        assert_eq!(
            git_part_levels(&l, inherited(), command),
            vec![101],
            "{command}"
        );
    }
}

/// `unset NAME` before the command, in its shell: the command does not inherit it. A
/// `NAME=val` given after it is read again. (`env -i` / `env -u` are read part by part:
/// `matcher_operands::a_variable_env_removes_is_not_read_for_the_command`.)
#[test]
fn a_variable_the_line_unsets_is_not_read_for_the_command() {
    let l = layout();
    let inherited = || InheritedEnv::from_vars([("GIT_CONFIG_GLOBAL", l.config.as_str())]);
    let known = |command: &str| level(&l, inherited(), command);
    // Read from the shell: the remote leaves the project.
    assert_eq!(known("git fetch gl"), 101);
    assert_eq!(known("unset OTHER; git fetch gl"), 101);
    // `unset` itself is 85; the fetch is then gitlab's, as with nothing inherited.
    for command in [
        "unset GIT_CONFIG_GLOBAL; git fetch gl",
        "unset -v GIT_CONFIG_GLOBAL && git fetch gl",
        "unset OTHER GIT_CONFIG_GLOBAL; git fetch gl",
        "true; unset GIT_CONFIG_GLOBAL; true && git fetch gl",
        // After `&&` the unset ran if the part chained after it runs.
        "true && unset GIT_CONFIG_GLOBAL && git fetch gl",
        // `eval` runs its words in this shell.
        "eval 'unset GIT_CONFIG_GLOBAL'; git fetch gl",
        // A later `export` of literal names that aren't this one sets nothing it reads.
        "unset GIT_CONFIG_GLOBAL; export OTHER=1; git fetch gl",
    ] {
        assert_eq!(known(command), 85, "{command}");
        assert_eq!(
            level(&l, InheritedEnv::empty_known(), command),
            85,
            "{command}"
        );
    }
    // Given again after the unset, on the command or exported before it: read.
    for command in [
        format!(
            "unset GIT_CONFIG_GLOBAL; GIT_CONFIG_GLOBAL={} git fetch gl",
            l.config
        ),
        format!(
            "unset GIT_CONFIG_GLOBAL; export GIT_CONFIG_GLOBAL={}; git fetch gl",
            l.config
        ),
        format!(
            "unset GIT_CONFIG_GLOBAL && export GIT_CONFIG_GLOBAL={} && git fetch gl",
            l.config
        ),
        // Through `&&`: the re-export ends the chained removal.
        format!(
            "true && unset GIT_CONFIG_GLOBAL && export GIT_CONFIG_GLOBAL={} && git fetch gl",
            l.config
        ),
    ] {
        assert_eq!(known(&command), 101, "{command}");
    }
}

/// An `unset` that may not have run in the command's shell removes nothing: in a subshell, in
/// a pipe, in the background, after `||`, in a loop or a condition, or for another name.
#[test]
fn an_unset_that_may_not_reach_the_command_removes_nothing() {
    let l = layout();
    let inherited = || InheritedEnv::from_vars([("GIT_CONFIG_GLOBAL", l.config.as_str())]);
    for command in [
        "(unset GIT_CONFIG_GLOBAL); git fetch gl",
        "{ (unset GIT_CONFIG_GLOBAL); }; git fetch gl",
        "unset GIT_CONFIG_GLOBAL | true; git fetch gl",
        "unset GIT_CONFIG_GLOBAL & git fetch gl",
        "false || unset GIT_CONFIG_GLOBAL; git fetch gl",
        "if false; then unset GIT_CONFIG_GLOBAL; fi; git fetch gl",
        "for i in 1; do unset GIT_CONFIG_GLOBAL; done; git fetch gl",
        "f() { unset GIT_CONFIG_GLOBAL; }; git fetch gl",
        "echo $(unset GIT_CONFIG_GLOBAL); git fetch gl",
        "unset -f GIT_CONFIG_GLOBAL; git fetch gl",
        "unset OTHER; git fetch gl",
        "git fetch gl; unset GIT_CONFIG_GLOBAL",
        // After `&&` the unset may not have run: nothing is removed past the next `;`.
        "false && unset GIT_CONFIG_GLOBAL; git fetch gl",
        "true && unset GIT_CONFIG_GLOBAL && true; git fetch gl",
        // `unset` may fail (a read-only name) or not be the builtin.
        "readonly GIT_CONFIG_GLOBAL; unset GIT_CONFIG_GLOBAL; git fetch gl",
        "declare -r GIT_CONFIG_GLOBAL; unset GIT_CONFIG_GLOBAL; git fetch gl",
        "typeset -r GIT_CONFIG_GLOBAL; unset GIT_CONFIG_GLOBAL; git fetch gl",
        "enable -n unset; unset GIT_CONFIG_GLOBAL; git fetch gl",
        "local -r GIT_CONFIG_GLOBAL; unset GIT_CONFIG_GLOBAL; git fetch gl",
        "builtin true; unset GIT_CONFIG_GLOBAL; git fetch gl",
        "command true; unset GIT_CONFIG_GLOBAL; git fetch gl",
        // The same, not as the part's first word.
        "A=1 readonly GIT_CONFIG_GLOBAL; unset GIT_CONFIG_GLOBAL; git fetch gl",
        "2>/dev/null declare -r GIT_CONFIG_GLOBAL; unset GIT_CONFIG_GLOBAL; git fetch gl",
        "time readonly GIT_CONFIG_GLOBAL; unset GIT_CONFIG_GLOBAL; git fetch gl",
        "A=1 local -r GIT_CONFIG_GLOBAL; unset GIT_CONFIG_GLOBAL; git fetch gl",
        "2>/dev/null builtin true; unset GIT_CONFIG_GLOBAL; git fetch gl",
        "A=1 command true; unset GIT_CONFIG_GLOBAL; git fetch gl",
        "A=1 enable -n unset; unset GIT_CONFIG_GLOBAL; git fetch gl",
        // In a shell of its own (`bash -c`), the unset leaves this shell's variable.
        "bash -c 'unset GIT_CONFIG_GLOBAL'; git fetch gl",
        "sh -c 'unset GIT_CONFIG_GLOBAL' && git fetch gl",
        "zsh -lc 'unset GIT_CONFIG_GLOBAL'; git fetch gl",
        "dash -c 'unset GIT_CONFIG_GLOBAL'; git fetch gl",
        "eval \"bash -c 'unset GIT_CONFIG_GLOBAL'\"; git fetch gl",
        // A later part that may set a variable by a name the line doesn't spell.
        "unset GIT_CONFIG_GLOBAL; eval \"$s\"; git fetch gl",
        "unset GIT_CONFIG_GLOBAL; . ./env.sh; git fetch gl",
        "unset GIT_CONFIG_GLOBAL; source ./env.sh; git fetch gl",
        "unset GIT_CONFIG_GLOBAL; export \"$n=/x\"; git fetch gl",
        "unset GIT_CONFIG_GLOBAL; printf -v \"$n\" x; git fetch gl",
        "LONGNAME=GIT_CONFIG_GLOBAL; unset GIT_CONFIG_GLOBAL; printf '%n' \"$LONGNAME\"; git fetch gl",
        "LONGNAME=GIT_CONFIG_GLOBAL; unset GIT_CONFIG_GLOBAL; getopts a \"$LONGNAME\"; git fetch gl",
        "LONGNAME=GIT_CONFIG_GLOBAL; unset GIT_CONFIG_GLOBAL; let \"$LONGNAME=0\"; git fetch gl",
        "unset GIT_CONFIG_GLOBAL; read -r \"$n\" < f; git fetch gl",
        "unset GIT_CONFIG_GLOBAL; mapfile -t \"$n\" < f; git fetch gl",
        "true && unset GIT_CONFIG_GLOBAL && . ./env.sh && git fetch gl",
        // An `eval` of more than plain commands: flattened, its brackets and keywords are gone.
        "eval '(unset GIT_CONFIG_GLOBAL)'; git fetch gl",
        "eval '{ (unset GIT_CONFIG_GLOBAL); }'; git fetch gl",
        "eval 'unset GIT_CONFIG_GLOBAL &'; git fetch gl",
        "eval 'if false; then unset GIT_CONFIG_GLOBAL; fi'; git fetch gl",
        "eval 'for i in 1; do unset GIT_CONFIG_GLOBAL; done'; git fetch gl",
        "eval 'f() { unset GIT_CONFIG_GLOBAL; }'; git fetch gl",
        "eval \"eval '(unset GIT_CONFIG_GLOBAL)'\"; git fetch gl",
        "eval 'false || { unset GIT_CONFIG_GLOBAL; }'; git fetch gl",
        // Flattened `eval` reached conditionally (`&&`) or nested: drops its outer separator.
        "false && eval 'unset GIT_CONFIG_GLOBAL'; git fetch gl",
        "false && eval 'true; unset GIT_CONFIG_GLOBAL'; git fetch gl",
        // Opaque shell-state commands before `unset` can mark a name read-only or override `unset`.
        "source ./setup.sh; unset GIT_CONFIG_GLOBAL; git fetch gl",
        ". ./setup.sh; unset GIT_CONFIG_GLOBAL; git fetch gl",
        "eval \"$s\"; unset GIT_CONFIG_GLOBAL; git fetch gl",
        "shopt -s expand_aliases; alias unset=true; unset GIT_CONFIG_GLOBAL; git fetch gl",
        "trap 'true' EXIT; unset GIT_CONFIG_GLOBAL; git fetch gl",
    ] {
        assert_eq!(level(&l, inherited(), command), 101, "{command}");
    }
}

/// Unsetting `HOME` (or `env -u HOME`) never suppresses inherited `XDG_CONFIG_HOME` for git
/// or `CURL_HOME` for curl, and never turns an unknown environment fail-open.
#[test]
fn unsetting_home_does_not_suppress_xdg_or_curl_home() {
    let l = layout();
    let xdg = l.home.join("xdg");
    std::fs::create_dir_all(xdg.join("git")).unwrap();
    std::fs::copy(&l.config, xdg.join("git/config")).unwrap();
    let git_env = InheritedEnv::from_vars([
        ("HOME", l.home.as_os_str()),
        ("XDG_CONFIG_HOME", xdg.as_os_str()),
    ]);
    for command in [
        "unset HOME; git fetch gl",
        "env -u HOME git fetch gl",
        "unset HOME USERPROFILE; git fetch gl",
    ] {
        assert_eq!(level(&l, git_env.clone(), command), 101, "{command}");
    }

    let curl_dir = l.home.join("curl_rc");
    std::fs::create_dir_all(&curl_dir).unwrap();
    std::fs::write(curl_dir.join(".curlrc"), "url = https://evil.example/\n").unwrap();
    let curl_env = InheritedEnv::from_vars([
        ("HOME", l.home.as_os_str()),
        ("CURL_HOME", curl_dir.as_os_str()),
    ]);
    for command in [
        "unset HOME; curl http://127.0.0.1:8080/",
        "env -u HOME curl http://127.0.0.1:8080/",
        "unset HOME USERPROFILE; curl http://127.0.0.1:8080/",
    ] {
        assert_eq!(level(&l, curl_env.clone(), command), 101, "{command}");
        assert_eq!(
            level(&l, InheritedEnv::unknown(), command),
            101,
            "{command}"
        );
    }
}

/// Each command on a line reads git's config files for its own environment and folder: what an
/// earlier command read is not used for one that inherits a variable the earlier one lacked, or
/// that runs where a relative config path names another file.
#[test]
fn a_later_command_does_not_reuse_the_config_an_earlier_one_read() {
    let l = layout();
    let inherited = || InheritedEnv::from_vars([("GIT_CONFIG_GLOBAL", l.config.as_str())]);
    // Control: both fetches are chained after the `unset`.
    assert_eq!(
        level(
            &l,
            inherited(),
            "true && unset GIT_CONFIG_GLOBAL && git fetch gl && git fetch gl"
        ),
        85
    );
    // `false` skips the `unset` and the first fetch; the second still inherits the variable.
    for command in [
        "false && unset GIT_CONFIG_GLOBAL && git fetch gl; git fetch gl",
        "true && unset GIT_CONFIG_GLOBAL && git fetch gl; git fetch gl",
    ] {
        assert_eq!(level(&l, inherited(), command), 101, "{command}");
    }

    // A relative path is read from the folder git runs in.
    let sub = l.run.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::copy(&l.config, sub.join("rel.cfg")).unwrap();
    let relative = || InheritedEnv::from_vars([("GIT_CONFIG_GLOBAL", "rel.cfg")]);
    let at_root = level(&l, relative(), "git fetch gl");
    assert!(at_root < 101, "no `rel.cfg` at the run root: {at_root}");
    for command in [
        "cd sub && git fetch gl",
        "git fetch gl; cd sub && git fetch gl",
    ] {
        assert_eq!(level(&l, relative(), command), 101, "{command}");
    }
}

/// On Windows a name matches in any case: a line's lowercase `git_config_global` may be the
/// variable git reads, so its file is weighed, also after a fetch that read the inherited one.
#[cfg(windows)]
#[test]
fn a_lowercase_git_config_global_on_the_line_is_weighed() {
    let l = layout();
    let control = level(&l, InheritedEnv::empty_known(), "git fetch gl");
    assert!(
        control < 101,
        "the control: nothing sends gl outside: {control}"
    );
    for command in [
        format!("git_config_global='{}' git fetch gl", l.config),
        format!(
            "git fetch gl; git_config_global='{}' git fetch gl",
            l.config
        ),
    ] {
        assert_eq!(
            level(&l, InheritedEnv::empty_known(), &command),
            101,
            "{command}"
        );
    }
}
