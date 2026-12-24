//! G1: `url.<base>.insteadOf` rules apply to a URL given on the command line, not only to
//! configured remotes. `git fetch https://example.com/repo.git` with a rule that rewrites
//! `https://example.com/` to a folder outside the project fetches from that folder, so it asks
//! (101) like `git fetch <outside-folder>` does.
#![allow(clippy::disallowed_types, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tamma_decide::matrix::command_map_fixtures::everyday_fixture_map;
use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, CommandMap, MatchContext, ShippedLevels, ToolCall,
};

fn fixture_map() -> &'static CommandMap {
    static MAP: std::sync::LazyLock<CommandMap> =
        std::sync::LazyLock::new(|| everyday_fixture_map(shipped_matrix()));
    &MAP
}

fn level(c: &MatchContext, cmd: &str) -> (String, u8) {
    let r = classify_call_with_map(
        shipped_matrix(),
        c,
        &ToolCall::Bash {
            command: cmd.into(),
        },
        fixture_map(),
        &ShippedLevels,
    );
    (r.action_id, r.level)
}

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn slashed(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// A repo with a network `origin`, a home whose `~/.gitconfig` holds `rules`, and a folder
/// outside the project (`{outside}` in `rules`).
fn ctx_with_rules(tag: &str, rules: &str) -> (Tmp, MatchContext) {
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let tmp = Tmp(std::env::temp_dir().join(format!(
        "tamma-decide-g1-{tag}-{}-{id}",
        std::process::id()
    )));
    let _ = std::fs::remove_dir_all(&tmp.0);
    let home = tmp.0.join("home");
    let repo = tmp.0.join("repo");
    let outside = tmp.0.join("outside");
    for d in [&home, &repo, &outside] {
        std::fs::create_dir_all(d).unwrap();
    }
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["remote", "add", "origin", "https://example.com/repo.git"][..],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
    }
    std::fs::write(
        home.join(".gitconfig"),
        rules.replace("{outside}", &slashed(&outside)),
    )
    .unwrap();
    let c = MatchContext::for_run(&repo)
        .with_project_root(&repo)
        .with_home_dir(&home)
        .with_log_fallbacks(false)
        .with_walk_budget(Duration::from_secs(600));
    (tmp, c)
}

const URL_COMMANDS: [&str; 3] = [
    "git fetch https://example.com/repo.git",
    "git pull https://example.com/repo.git main",
    "git ls-remote https://example.com/repo.git",
];

#[test]
fn a_url_operand_rewritten_to_an_outside_folder_asks() {
    let (_t, c) = ctx_with_rules(
        "out",
        "[url \"{outside}/\"]\n\tinsteadOf = https://example.com/\n",
    );
    for cmd in URL_COMMANDS {
        let (id, lv) = level(&c, cmd);
        assert_eq!(lv, 101, "`{cmd}` got {id} ({lv})");
    }
}

#[test]
fn a_shorthand_operand_rewritten_to_an_outside_folder_asks() {
    let (_t, c) = ctx_with_rules("short", "[url \"{outside}/\"]\n\tinsteadOf = gh:\n");
    let (id, lv) = level(&c, "git fetch gh:org/repo");
    assert_eq!(lv, 101, "got {id} ({lv})");
}

#[test]
fn a_url_operand_with_no_rule_or_a_network_rule_keeps_its_level() {
    // The same commands with no rule, and with a rule to another network host, score alike:
    // only a rule that leads to a local folder changes the answer.
    let (_t, plain) = ctx_with_rules("plain", "");
    let (_u, net) = ctx_with_rules(
        "net",
        "[url \"https://mirror.example.org/\"]\n\tinsteadOf = https://example.com/\n",
    );
    for cmd in URL_COMMANDS {
        let base = level(&plain, cmd);
        assert!(base.1 < 101, "`{cmd}` with no rule: {base:?}");
        assert_eq!(level(&net, cmd), base, "`{cmd}` with a network rule");
    }
}

#[test]
fn a_push_instead_of_rule_does_not_change_a_fetch() {
    // `pushInsteadOf` rewrites pushes only.
    let (_t, plain) = ctx_with_rules("plain-push", "");
    let (_u, c) = ctx_with_rules(
        "pushonly",
        "[url \"{outside}/\"]\n\tpushInsteadOf = https://example.com/\n",
    );
    for cmd in URL_COMMANDS {
        assert_eq!(level(&c, cmd), level(&plain, cmd), "`{cmd}`");
    }
}
