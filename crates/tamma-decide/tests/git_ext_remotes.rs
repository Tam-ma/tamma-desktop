//! G2: an `ext::` remote runs a command of the URL's choosing, so a fetch, pull or ls-remote
//! through it asks (101), whether the URL is a configured remote, a command-line operand or what
//! an `insteadOf` rule rewrites a URL to.
#![allow(clippy::disallowed_types, clippy::unwrap_used)]

use std::path::PathBuf;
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

/// A repo whose `origin` is `origin_url`, with `~/.gitconfig` holding `global`.
fn ctx(tag: &str, origin_url: &str, global: &str) -> (Tmp, MatchContext) {
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let tmp = Tmp(std::env::temp_dir().join(format!(
        "tamma-decide-g2-{tag}-{}-{id}",
        std::process::id()
    )));
    let _ = std::fs::remove_dir_all(&tmp.0);
    let home = tmp.0.join("home");
    let repo = tmp.0.join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["remote", "add", "origin", origin_url][..],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
    }
    std::fs::write(home.join(".gitconfig"), global).unwrap();
    let c = MatchContext::for_run(&repo)
        .with_project_root(&repo)
        .with_home_dir(&home)
        .with_log_fallbacks(false)
        .with_walk_budget(Duration::from_secs(600));
    (tmp, c)
}

fn assert_asks(c: &MatchContext, cmd: &str) {
    let (id, lv) = level(c, cmd);
    assert_eq!(lv, 101, "`{cmd}` got {id} ({lv})");
}

#[test]
fn a_configured_ext_remote_asks() {
    let (_t, c) = ctx("configured", "ext::sh -c true", "");
    for cmd in [
        "git fetch origin",
        "git pull origin main",
        "git ls-remote origin",
        "git fetch --all",
        "git fetch",
    ] {
        assert_asks(&c, cmd);
    }
}

#[test]
fn an_ext_operand_asks() {
    let (_t, c) = ctx("operand", "https://example.com/repo.git", "");
    for cmd in [
        "git fetch 'ext::sh -c true'",
        "git pull 'ext::sh -c true' main",
        "git ls-remote 'ext::sh -c true'",
        "git fetch 'EXT::sh -c true'",
    ] {
        assert_asks(&c, cmd);
    }
}

#[test]
fn a_url_rewritten_to_ext_asks() {
    let (_t, c) = ctx(
        "rewritten",
        "https://example.com/repo.git",
        "[url \"ext::sh -c true \"]\n\tinsteadOf = gh:\n",
    );
    assert_asks(&c, "git fetch gh:org/repo");
}

#[test]
fn a_network_operand_is_not_an_ext_remote() {
    // The same repo and command shape with a network URL keeps its usual level.
    let (_t, c) = ctx("network", "https://example.com/repo.git", "");
    let (id, lv) = level(&c, "git fetch https://example.com/other.git");
    assert!(lv < 101, "got {id} ({lv})");
}
