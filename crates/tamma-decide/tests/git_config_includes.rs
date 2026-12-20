//! The remote URL check follows git config includes, as git does: `[include] path` and
//! `[includeIf "gitdir:…"]`, `gitdir/i:` and `onbranch:` in the repo, global, XDG and system
//! configs. Relative paths resolve from the including file's folder and `~/` from home. A
//! missing include is skipped; a cycle, an include nested deeper than git allows (10), or one
//! that cannot be read fails closed.
//!
//! Every case uses a network `origin` (`https://example.com/repo.git`, `git fetch origin` = 3)
//! and an include that rewrites `https://example.com/` somewhere. An include that is followed and
//! rewrites it to a folder outside the project gives 101; one that rewrites it to another network
//! host, or that is not followed, leaves 3.
#![allow(clippy::disallowed_types, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tamma_decide::matrix::command_map_fixtures::everyday_fixture_map;
use tamma_decide::matrix::{
    classify_call_with_map, measure_reads, shipped_matrix, CommandMap, MatchContext, ShippedLevels,
    ToolCall,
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
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "tamma-decide-incl-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A path as a gitconfig value may hold it: `\` starts an escape there, so a Windows path is
/// written with `/` (the same path to git).
fn slashed(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// A repo at `<home>/work/repo` on branch `main` with a network `origin`, a home and a folder
/// outside the project.
struct Fixture {
    _tmp: Tmp,
    home: PathBuf,
    repo: PathBuf,
    outside: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let tmp = Tmp::new(tag);
        let home = tmp.0.join("home");
        let repo = home.join("work/repo");
        let outside = tmp.0.join("outside");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["remote", "add", "origin", "https://example.com/repo.git"][..],
        ] {
            let st = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?}");
        }
        Self {
            _tmp: tmp,
            home,
            repo,
            outside,
        }
    }

    fn ctx(&self) -> MatchContext {
        MatchContext::for_run(&self.repo)
            .with_project_root(&self.repo)
            .with_home_dir(&self.home)
            .with_log_fallbacks(false)
            .with_walk_budget(Duration::from_secs(600))
    }

    /// A config body that rewrites `origin` to the folder outside the project.
    fn to_outside(&self) -> String {
        format!(
            "[url \"{}/\"]\n\tinsteadOf = https://example.com/\n",
            slashed(&self.outside)
        )
    }

    fn write(&self, rel_to_home: &str, body: &str) -> PathBuf {
        let p = self.home.join(rel_to_home);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, body).unwrap();
        p
    }

    fn fetch_level(&self) -> (String, u8) {
        level(&self.ctx(), "git fetch origin")
    }
}

/// A network rewrite to another host is not a local path: it stays a network fetch.
const TO_NETWORK: &str =
    "[url \"https://mirror.example.org/\"]\n\tinsteadOf = https://example.com/\n";

#[test]
fn a_network_fetch_with_no_includes_is_low() {
    let f = Fixture::new("none");
    assert_eq!(f.fetch_level(), ("git.fetch".to_owned(), 3));
}

#[test]
fn a_plain_include_with_no_rewrite_keeps_a_network_fetch_low() {
    let f = Fixture::new("plain");
    f.write(".gitconfig", "[include]\n\tpath = extra.gitconfig\n");
    f.write("extra.gitconfig", "[user]\n\tname = Someone\n");
    assert_eq!(f.fetch_level(), ("git.fetch".to_owned(), 3));
}

#[test]
fn an_include_that_rewrites_to_an_outside_folder_asks() {
    let f = Fixture::new("incl-out");
    f.write(".gitconfig", "[include]\n\tpath = extra.gitconfig\n");
    f.write("extra.gitconfig", &f.to_outside());
    let (id, lv) = f.fetch_level();
    assert_eq!(lv, 101, "got {id} ({lv})");
    // The same rule reached from the repo's own config.
    let g = Fixture::new("incl-out-repo");
    std::fs::write(g.home.join("repo-extra.gitconfig"), g.to_outside()).unwrap();
    let cfg = g.repo.join(".git/config");
    let mut text = std::fs::read_to_string(&cfg).unwrap();
    text.push_str("[include]\n\tpath = ~/repo-extra.gitconfig\n");
    std::fs::write(&cfg, text).unwrap();
    let (id, lv) = g.fetch_level();
    assert_eq!(lv, 101, "repo config include: got {id} ({lv})");
}

#[test]
fn an_include_that_rewrites_to_another_network_host_stays_low() {
    let f = Fixture::new("incl-net");
    f.write(".gitconfig", "[include]\n\tpath = extra.gitconfig\n");
    f.write("extra.gitconfig", TO_NETWORK);
    assert_eq!(f.fetch_level(), ("git.fetch".to_owned(), 3));
}

#[test]
fn include_if_gitdir_applies_only_to_matching_repos() {
    let f = Fixture::new("gitdir");
    f.write("outside.inc", &f.to_outside());
    f.write(
        ".gitconfig",
        "[includeIf \"gitdir:~/work/\"]\n\tpath = outside.inc\n",
    );
    let (id, lv) = f.fetch_level();
    assert_eq!(lv, 101, "matching gitdir: got {id} ({lv})");

    let g = Fixture::new("gitdir-no");
    g.write("outside.inc", &g.to_outside());
    g.write(
        ".gitconfig",
        "[includeIf \"gitdir:~/elsewhere/\"]\n\tpath = outside.inc\n",
    );
    assert_eq!(g.fetch_level(), ("git.fetch".to_owned(), 3), "no match");

    // A pattern that is not absolute matches at any depth (`**/` in front).
    let h = Fixture::new("gitdir-rel");
    h.write("outside.inc", &h.to_outside());
    h.write(
        ".gitconfig",
        "[includeIf \"gitdir:work/repo/.git\"]\n\tpath = outside.inc\n",
    );
    let (id, lv) = h.fetch_level();
    assert_eq!(lv, 101, "relative gitdir pattern: got {id} ({lv})");

    // `*` stays inside one folder name: `~/*/.git` does not reach `~/work/repo/.git`.
    let k = Fixture::new("gitdir-star");
    k.write("outside.inc", &k.to_outside());
    k.write(
        ".gitconfig",
        "[includeIf \"gitdir:~/*/.git\"]\n\tpath = outside.inc\n",
    );
    assert_eq!(k.fetch_level(), ("git.fetch".to_owned(), 3), "`*` and `/`");
}

#[test]
fn include_if_gitdir_i_ignores_case_and_gitdir_does_not() {
    let f = Fixture::new("gitdir-i");
    f.write("outside.inc", &f.to_outside());
    f.write(
        ".gitconfig",
        "[includeIf \"gitdir/i:~/WORK/\"]\n\tpath = outside.inc\n",
    );
    let (id, lv) = f.fetch_level();
    assert_eq!(lv, 101, "gitdir/i: got {id} ({lv})");

    let g = Fixture::new("gitdir-case");
    g.write("outside.inc", &g.to_outside());
    g.write(
        ".gitconfig",
        "[includeIf \"gitdir:~/WORK/\"]\n\tpath = outside.inc\n",
    );
    assert_eq!(
        g.fetch_level(),
        ("git.fetch".to_owned(), 3),
        "gitdir: is exact"
    );
}

#[test]
fn include_if_onbranch_applies_whatever_the_branch() {
    // The same command can switch branches before git reads its config
    // (`git checkout -b release/x && git fetch origin`), so the branch checked out now says
    // nothing: an `onbranch:` include applies whether it matches today or not.
    for (tag, pattern) in [("onbranch", "main"), ("onbranch-other", "release/")] {
        let f = Fixture::new(tag);
        f.write("outside.inc", &f.to_outside());
        f.write(
            ".gitconfig",
            &format!("[includeIf \"onbranch:{pattern}\"]\n\tpath = outside.inc\n"),
        );
        let (id, lv) = f.fetch_level();
        assert_eq!(lv, 101, "onbranch:{pattern}: got {id} ({lv})");
    }
}

#[test]
fn an_unknown_include_if_condition_is_ignored_as_git_does() {
    let f = Fixture::new("unknown-cond");
    f.write("outside.inc", &f.to_outside());
    f.write(
        ".gitconfig",
        "[includeIf \"nosuchcondition:x\"]\n\tpath = outside.inc\n",
    );
    assert_eq!(f.fetch_level(), ("git.fetch".to_owned(), 3));
}

#[test]
fn a_missing_include_is_skipped() {
    let f = Fixture::new("missing");
    f.write(".gitconfig", "[include]\n\tpath = ~/.gitconfig.local\n");
    assert_eq!(f.fetch_level(), ("git.fetch".to_owned(), 3));
}

#[test]
fn relative_include_paths_resolve_from_the_including_file() {
    let f = Fixture::new("relative");
    // `~/.gitconfig` includes `conf/a.inc`; `a.inc` includes `b.inc`, which is found next to
    // `a.inc` (in `conf/`), not next to `~/.gitconfig` or in the repo.
    f.write(".gitconfig", "[include]\n\tpath = conf/a.inc\n");
    f.write("conf/a.inc", "[include]\n\tpath = b.inc\n");
    f.write("conf/b.inc", &f.to_outside());
    f.write("b.inc", TO_NETWORK);
    let (id, lv) = f.fetch_level();
    assert_eq!(lv, 101, "got {id} ({lv})");
}

/// A config Tamma cannot follow fails closed: never the low level of a network fetch.
fn assert_fails_closed(f: &Fixture, what: &str) {
    let (id, lv) = f.fetch_level();
    assert!(lv >= 85, "{what}: got {id} ({lv}), want it to fail closed");
}

#[test]
fn an_include_cycle_fails_closed() {
    let f = Fixture::new("cycle");
    f.write(".gitconfig", "[include]\n\tpath = a.inc\n");
    f.write("a.inc", &format!("{TO_NETWORK}[include]\n\tpath = b.inc\n"));
    f.write("b.inc", "[include]\n\tpath = a.inc\n");
    assert_fails_closed(&f, "a -> b -> a");
}

#[test]
fn an_include_cycle_stops_at_the_first_repeat() {
    // git itself only stops a cycle at its depth limit; Tamma stops when a file comes round
    // again, so each file in the cycle is read once rather than once per level.
    let f = Fixture::new("cycle-reads");
    f.write(".gitconfig", "[include]\n\tpath = a.inc\n");
    f.write("a.inc", "[include]\n\tpath = b.inc\n");
    f.write("b.inc", "[include]\n\tpath = a.inc\n");
    let ((_, lv), reads) = measure_reads(|| level(&f.ctx(), "git ls-remote origin"));
    assert!(lv >= 85, "a cycle fails closed, got {lv}");
    let a_reads = reads
        .files_read
        .iter()
        .filter(|(p, _)| p.file_name().is_some_and(|n| n == "a.inc"))
        .count();
    assert_eq!(
        a_reads, 1,
        "a.inc read {a_reads} times: {:?}",
        reads.files_read
    );
}

#[test]
fn include_paths_count_toward_the_entry_cap() {
    // 10,001 includes of a file that does not exist: each is skipped, but together they pass
    // `MAX_GIT_CONFIG_ENTRIES` (10k), so the config fails closed instead of being walked.
    let f = Fixture::new("incl-cap");
    let mut body = String::from("[include]\n");
    for i in 0..10_001 {
        body.push_str(&format!("\tpath = missing-{i}.inc\n"));
    }
    f.write(".gitconfig", &body);
    assert_fails_closed(&f, "10,001 include paths");

    let g = Fixture::new("incl-under-cap");
    let mut body = String::from("[include]\n");
    for i in 0..9_990 {
        body.push_str(&format!("\tpath = missing-{i}.inc\n"));
    }
    g.write(".gitconfig", &body);
    assert_eq!(
        g.fetch_level(),
        ("git.fetch".to_owned(), 3),
        "9,990 include paths"
    );
}

#[test]
fn includes_nested_deeper_than_git_allows_fail_closed() {
    // git follows 10 levels of includes and refuses an 11th.
    let chain = |f: &Fixture, levels: usize| {
        f.write(".gitconfig", "[include]\n\tpath = inc1\n");
        for i in 1..levels {
            f.write(
                &format!("inc{i}"),
                &format!("[include]\n\tpath = inc{}\n", i + 1),
            );
        }
        f.write(&format!("inc{levels}"), &f.to_outside());
    };
    let f = Fixture::new("depth-10");
    chain(&f, 10);
    let (id, lv) = f.fetch_level();
    assert_eq!(lv, 101, "10 levels are followed: got {id} ({lv})");

    let g = Fixture::new("depth-11");
    chain(&g, 11);
    // The 11th level would rewrite to a network host: only failing closed keeps it from 3.
    g.write("inc11", TO_NETWORK);
    assert_fails_closed(&g, "11 levels");
}

#[test]
fn an_include_that_cannot_be_read_fails_closed() {
    let f = Fixture::new("unreadable");
    std::fs::create_dir_all(f.home.join("a-folder.inc")).unwrap();
    f.write(".gitconfig", "[include]\n\tpath = a-folder.inc\n");
    assert_fails_closed(&f, "an include that is a folder");
}

#[test]
fn an_include_that_sets_a_hooks_path_still_counts_as_a_hook() {
    // A plain include no longer counts as a hook; one that sets `core.hooksPath` still does, so
    // git forms that may run a hook (a fetch updates refs) stay raised.
    let f = Fixture::new("hooks-path");
    f.write(".gitconfig", "[include]\n\tpath = hooks.inc\n");
    f.write("hooks.inc", "[core]\n\thooksPath = /somewhere/hooks\n");
    let (id, lv) = f.fetch_level();
    assert!(lv >= 85, "got {id} ({lv}), want the hook raise");
}

#[test]
fn an_include_tamma_cannot_follow_still_counts_as_a_hook() {
    // Creating a branch may run a hook but reads no remote: only the hook check can raise it.
    // Includes that cannot be followed (a cycle) count as a possible `core.hooksPath`, as any
    // include did before.
    let plain = Fixture::new("hooks-plain");
    plain.write(".gitconfig", "[include]\n\tpath = a.inc\n");
    plain.write("a.inc", "[user]\n\tname = Someone\n");
    let (base_id, base) = level(&plain.ctx(), "git checkout -b feature");

    let f = Fixture::new("hooks-cycle");
    f.write(".gitconfig", "[include]\n\tpath = a.inc\n");
    f.write("a.inc", "[include]\n\tpath = .gitconfig\n");
    let (id, lv) = level(&f.ctx(), "git checkout -b feature");
    assert!(
        lv > base,
        "unfollowable include: got {id} ({lv}), want above a followed one: {base_id} ({base})"
    );
}

#[test]
fn an_include_the_agent_may_write_first_fails_closed() {
    // A file in the run (or project) can be written by the same command before git reads it
    // (`echo '[core]hooksPath=…' > shared.gitconfig && git checkout -b x`), so what it holds now
    // says nothing. That holds whether it exists yet or not.
    for (tag, exists) in [("run-incl", true), ("run-incl-missing", false)] {
        let f = Fixture::new(tag);
        if exists {
            std::fs::write(
                f.repo.join("shared.gitconfig"),
                "[user]\n\tname = Someone\n",
            )
            .unwrap();
        }
        let cfg = f.repo.join(".git/config");
        let mut text = std::fs::read_to_string(&cfg).unwrap();
        text.push_str("[include]\n\tpath = ../shared.gitconfig\n");
        std::fs::write(&cfg, text).unwrap();
        assert_fails_closed(&f, tag);
        let (id, lv) = level(&f.ctx(), "git checkout -b feature");
        assert!(lv >= 85, "{tag}: a possible hook, got {id} ({lv})");
    }
}

/// An include named through a link in the run is still a file the agent can change first: the
/// link itself is in the run, so the command can replace it (`rm shared && mkdir shared && echo
/// … > shared/x.gitconfig && git fetch`). Where the link points today says nothing.
#[cfg(unix)]
#[test]
fn an_include_through_a_link_in_the_run_fails_closed() {
    for (tag, folder_link) in [("run-link-dir", true), ("run-link-file", false)] {
        let f = Fixture::new(tag);
        std::fs::write(
            f.outside.join("shared.gitconfig"),
            "[user]\n\tname = Someone\n",
        )
        .unwrap();
        let include = if folder_link {
            std::os::unix::fs::symlink(&f.outside, f.repo.join("shared")).unwrap();
            "../shared/shared.gitconfig"
        } else {
            std::os::unix::fs::symlink(
                f.outside.join("shared.gitconfig"),
                f.repo.join("shared.gitconfig"),
            )
            .unwrap();
            "../shared.gitconfig"
        };
        let cfg = f.repo.join(".git/config");
        let mut text = std::fs::read_to_string(&cfg).unwrap();
        text.push_str(&format!("[include]\n\tpath = {include}\n"));
        std::fs::write(&cfg, text).unwrap();
        assert_fails_closed(&f, tag);
        let (id, lv) = level(&f.ctx(), "git checkout -b feature");
        assert!(lv >= 85, "{tag}: a possible hook, got {id} ({lv})");
    }
}

#[cfg(unix)]
#[test]
fn include_if_gitdir_matches_through_links_as_git_does() {
    // git tries the git dir before and after links are resolved.
    // 1. The pattern names the repo through a link: `~/link` -> `~/work`.
    let f = Fixture::new("gitdir-link-pattern");
    std::os::unix::fs::symlink(f.home.join("work"), f.home.join("link")).unwrap();
    f.write("outside.inc", &f.to_outside());
    f.write(
        ".gitconfig",
        "[includeIf \"gitdir:~/link/\"]\n\tpath = outside.inc\n",
    );
    let (id, lv) = f.fetch_level();
    assert_eq!(lv, 101, "pattern through a link: got {id} ({lv})");

    // 2. The run is given through a link, and the pattern names that path.
    let g = Fixture::new("gitdir-link-run");
    std::os::unix::fs::symlink(g.home.join("work"), g.home.join("alias")).unwrap();
    g.write("outside.inc", &g.to_outside());
    g.write(
        ".gitconfig",
        "[includeIf \"gitdir:alias/repo/.git\"]\n\tpath = outside.inc\n",
    );
    let via_link = g.home.join("alias/repo");
    let c = MatchContext::for_run(&via_link)
        .with_project_root(&via_link)
        .with_home_dir(&g.home)
        .with_log_fallbacks(false)
        .with_walk_budget(Duration::from_secs(600));
    let (id, lv) = level(&c, "git fetch origin");
    assert_eq!(lv, 101, "run through a link: got {id} ({lv})");
}
