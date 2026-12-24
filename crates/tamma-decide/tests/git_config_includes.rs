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

#[path = "support/walk_budget.rs"]
mod walk_budget;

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
        // Tamma's own spelling, as a run's folders have. On Windows the temp folder may be a
        // short name (`RUNNER~1`), and a `cd` to a folder with a `~` in it is an unknown folder:
        // every fetch after it would be 101, whatever the repo.
        Self(tamma_core::paths::canonicalize(p).unwrap())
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
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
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
fn an_unknown_include_if_condition_fails_closed() {
    // git ignores a kind of condition it doesn't know, but a later git may know it and apply
    // the include: Tamma can't tell, so the config fails closed, even when the include would
    // only rewrite to another network host.
    let f = Fixture::new("unknown-cond");
    f.write("network.inc", TO_NETWORK);
    f.write(
        ".gitconfig",
        "[includeIf \"nosuchcondition:x\"]\n\tpath = network.inc\n",
    );
    assert_fails_closed(&f, "an unknown kind of condition");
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
    let (level, reads) = measure_reads(|| g.fetch_level());
    assert_eq!(level, ("git.fetch".to_owned(), 3), "9,990 include paths");
    // Two looks for each include, each of the three times the config is judged, and a few for the
    // rest: a bound on the work that holds on a slow machine too (#1121).
    assert!(
        reads.disk_calls <= 61_000,
        "9,990 include paths took {} looks at the disk",
        reads.disk_calls
    );
}

/// A home config with `n` includes of files that don't exist, named `<dir>missing-<i>.inc`, and
/// how many looks at the disk judging `git fetch origin` with it takes.
fn disk_calls_with_missing_includes(n: usize, dir: &str) -> ((String, u8), usize) {
    let f = Fixture::new("disk-calls");
    let mut body = String::from("[include]\n");
    for i in 0..n {
        body.push_str(&format!("\tpath = {dir}missing-{i}.inc\n"));
    }
    f.write(".gitconfig", &body);
    let (level, reads) = measure_reads(|| f.fetch_level());
    (level, reads.disk_calls)
}

#[test]
fn a_missing_include_costs_two_looks_at_the_disk() {
    // A repository or home config can name thousands of files that don't exist (#1121): on
    // Windows each look takes a fraction of a millisecond. The home config is judged three
    // times for one fetch, and each time an include costs one look when it is read and one when
    // its place is judged, however deep its folder is and whether that exists. It was 21 to 27
    // each time.
    const JUDGED: usize = 3;
    for dir in ["", "no/such/folder/"] {
        let (few_level, few) = disk_calls_with_missing_includes(100, dir);
        let (many_level, many) = disk_calls_with_missing_includes(300, dir);
        assert_eq!(few_level, ("git.fetch".to_owned(), 3), "{dir:?}");
        assert_eq!(many_level, few_level, "{dir:?}");
        assert!(few > 100, "{dir:?}: the meter counts, got {few}");
        let more = many - few;
        assert!(
            more <= 200 * JUDGED * 2,
            "{dir:?}: 200 more includes took {more} more looks at the disk"
        );
    }
}

#[test]
fn a_config_past_the_entry_cap_is_not_looked_at_again() {
    // Read up to the cap, one look for each include; where they are is not judged any more, as
    // the config has failed closed already.
    let ((id, lv), calls) = disk_calls_with_missing_includes(10_001, "");
    assert!(lv >= 85, "got {id} ({lv}), want it to fail closed");
    assert!(calls <= 10_001 + 200, "{calls} looks at the disk");
}

#[test]
fn a_rewrite_read_before_the_entry_cap_still_counts() {
    // The rules read before a config fails closed still raise the answer (85 to 101), so the
    // cap is not checked ahead of following the includes.
    let f = Fixture::new("cap-after-rewrite");
    f.write("outside.inc", &f.to_outside());
    let mut body = String::from("[include]\n\tpath = outside.inc\n");
    for i in 0..10_001 {
        body.push_str(&format!("\tpath = missing-{i}.inc\n"));
    }
    f.write(".gitconfig", &body);
    let (id, lv) = f.fetch_level();
    assert_eq!(lv, 101, "got {id} ({lv})");
}

#[test]
fn each_include_in_a_shared_folder_is_judged_on_its_own() {
    // The folder is resolved once for all its files; each file is still looked at.
    let f = Fixture::new("shared-folder");
    let shared = f.home.join("shared");
    std::fs::create_dir_all(&shared).unwrap();
    let names = |last: &str| {
        let mut body = String::from("[include]\n");
        for i in 0..20 {
            body.push_str(&format!("\tpath = shared/missing-{i}.inc\n"));
        }
        body.push_str(&format!("\tpath = {last}\n"));
        body
    };
    f.write(".gitconfig", &names("shared/last.inc"));
    assert_eq!(f.fetch_level(), ("git.fetch".to_owned(), 3));

    // Out of the shared folder and into the run, to a file that isn't there yet.
    f.write(".gitconfig", &names("shared/../work/repo/later.inc"));
    assert_fails_closed(&f, "`..` from the shared folder into the run");

    #[cfg(unix)]
    {
        // A link in the shared folder to a file in the run that isn't there yet: the read finds
        // nothing, but the agent can create it.
        std::os::unix::fs::symlink(f.repo.join("later.inc"), shared.join("last.inc")).unwrap();
        f.write(".gitconfig", &names("shared/last.inc"));
        assert_fails_closed(
            &f,
            "a link from the shared folder to a missing file in the run",
        );

        // The shared folder is itself a link into the run.
        std::fs::remove_dir_all(&shared).unwrap();
        std::os::unix::fs::symlink(&f.repo, &shared).unwrap();
        f.write(".gitconfig", &names("shared/last.inc"));
        assert_fails_closed(&f, "the shared folder is a link into the run");
    }
}

#[test]
fn includes_nested_deeper_than_git_allows_fail_closed() {
    // git reads ten levels of includes below the top file and stops at an eleventh that exists
    // (config.c `handle_path_include`: `if (++inc->depth > MAX_INCLUDE_DEPTH) die(...)`, with
    // `MAX_INCLUDE_DEPTH` 10, after `access_or_die` found the file).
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

    // git checks the depth only for a file that is there: a missing 11th level is skipped.
    let h = Fixture::new("depth-11-missing");
    chain(&h, 10);
    h.write("inc10", &format!("{TO_NETWORK}[include]\n\tpath = inc11\n"));
    assert_eq!(
        h.fetch_level(),
        ("git.fetch".to_owned(), 3),
        "a missing 11th level is skipped"
    );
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
    // git (`include_by_gitdir`) matches the git dir resolved through links, then as the command
    // reaches it; it never resolves links in the pattern.
    // 1. The pattern names the repo through a link (`~/link` -> `~/work`) and the run is reached
    //    without it: git doesn't apply the include.
    let f = Fixture::new("gitdir-link-pattern");
    std::os::unix::fs::symlink(f.home.join("work"), f.home.join("link")).unwrap();
    f.write("outside.inc", &f.to_outside());
    f.write(
        ".gitconfig",
        "[includeIf \"gitdir:~/link/\"]\n\tpath = outside.inc\n",
    );
    assert_eq!(
        f.fetch_level(),
        ("git.fetch".to_owned(), 3),
        "git doesn't resolve links in the pattern"
    );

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
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&via_link)
        .with_home_dir(&g.home)
        .with_log_fallbacks(false)
        .with_walk_budget(Duration::from_secs(600));
    let (id, lv) = level(&c, "git fetch origin");
    assert_eq!(lv, 101, "run through a link: got {id} ({lv})");
}

/// An include file is judged by where it is, not how it is spelled: a link outside the run that
/// points into it, a `..` after such a link (the kernel resolves it from the link's target), and
/// on a case-insensitive disk a spelling that differs only in case all reach a file the command
/// can write first.
#[test]
fn an_include_that_reaches_into_the_run_another_way_fails_closed() {
    type MakeInclude = Box<dyn Fn(&Fixture) -> String>;
    let mut cases: Vec<(&str, MakeInclude)> = Vec::new();
    #[cfg(unix)]
    {
        cases.push((
            "home-link-into-run",
            Box::new(|f: &Fixture| {
                std::fs::create_dir_all(f.repo.join("sub")).unwrap();
                std::fs::write(f.repo.join("sub/x.inc"), "[user]\n\tname = Someone\n").unwrap();
                std::os::unix::fs::symlink(f.repo.join("sub"), f.home.join("lnk")).unwrap();
                "~/lnk/x.inc".to_owned()
            }),
        ));
        cases.push((
            "home-link-dotdot",
            Box::new(|f: &Fixture| {
                std::fs::create_dir_all(f.repo.join("sub")).unwrap();
                std::fs::write(f.repo.join("x.inc"), "[user]\n\tname = Someone\n").unwrap();
                std::os::unix::fs::symlink(f.repo.join("sub"), f.home.join("lnk")).unwrap();
                "~/lnk/../x.inc".to_owned()
            }),
        ));
    }
    cases.push((
        "case-swap",
        Box::new(|f: &Fixture| {
            std::fs::write(f.repo.join("x.inc"), "[user]\n\tname = Someone\n").unwrap();
            slashed(&f.home.join("WORK/repo/x.inc"))
        }),
    ));
    for (tag, make) in cases {
        let f = Fixture::new(tag);
        let include = make(&f);
        if tag == "case-swap" && std::fs::metadata(f.home.join("WORK")).is_err() {
            // A case-sensitive disk: `WORK` is another folder, not the run.
            continue;
        }
        f.write(".gitconfig", &format!("[include]\n\tpath = {include}\n"));
        assert_fails_closed(&f, tag);
        let (id, lv) = level(&f.ctx(), "git checkout -b feature");
        assert!(lv >= 85, "{tag}: a possible hook, got {id} ({lv})");
    }
}

/// The project and scratch folders are as writable as the run: an include there fails closed
/// even when the run is elsewhere.
#[test]
fn an_include_in_the_project_or_scratch_folder_fails_closed() {
    for tag in ["in-project", "in-scratch"] {
        let f = Fixture::new(tag);
        let proj = f.outside.join("project");
        let scratch = f.outside.join("scratch");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        let dir = if tag == "in-project" { &proj } else { &scratch };
        std::fs::write(dir.join("x.inc"), "[user]\n\tname = Someone\n").unwrap();
        f.write(
            ".gitconfig",
            &format!("[include]\n\tpath = {}\n", slashed(&dir.join("x.inc"))),
        );
        let c = MatchContext::for_run(&f.repo)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_project_root(&proj)
            .with_scratch_root(&scratch)
            .with_home_dir(&f.home)
            .with_log_fallbacks(false)
            .with_walk_budget(Duration::from_secs(600));
        let (id, lv) = level(&c, "git fetch origin");
        assert!(lv >= 85, "{tag}: got {id} ({lv}), want it to fail closed");
    }
}

/// `includeIf "gitdir:"` in the global config is judged against the repo the command runs in,
/// not the run's: a nested repo it matches gets the include, in the same line as a fetch in the
/// run (whose rules are cached per git dir, not reused).
#[test]
fn include_if_gitdir_is_judged_against_the_repo_the_command_runs_in() {
    let f = Fixture::new("nested-repo");
    let nested = f.repo.join("vendor/lib");
    std::fs::create_dir_all(&nested).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["remote", "add", "origin", "https://example.com/repo.git"][..],
    ] {
        let st = Command::new("git")
            .args(args)
            .current_dir(&nested)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?}");
    }
    f.write("outside.inc", &f.to_outside());
    f.write(
        ".gitconfig",
        "[includeIf \"gitdir:**/vendor/**\"]\n\tpath = outside.inc\n",
    );
    assert_eq!(
        f.fetch_level(),
        ("git.fetch".to_owned(), 3),
        "the run's repo doesn't match"
    );
    for cmd in [
        "cd vendor/lib && git fetch origin",
        "git -C vendor/lib fetch origin",
        "env -C vendor/lib git fetch origin",
        "git fetch origin && cd vendor/lib && git fetch origin",
        "cd vendor/lib && git push origin main",
    ] {
        let (id, lv) = level(&f.ctx(), cmd);
        assert_eq!(lv, 101, "`{cmd}`: got {id} ({lv})");
    }
}

/// A network `origin` of the run's repo makes no fetch or push low in another repo: there,
/// git runs outside the run. (Inside the run, a git form only matches in the run's own repo, so
/// which repo's remotes a form reads can't change a level.)
#[test]
fn a_remote_of_the_run_repo_is_not_trusted_in_another_repo() {
    let f = Fixture::new("other-remote");
    let other = f.outside.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let st = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(&other)
        .status()
        .unwrap();
    assert!(st.success());
    assert_eq!(
        f.fetch_level(),
        ("git.fetch".to_owned(), 3),
        "the run's origin"
    );
    for sub in ["fetch origin", "push origin main"] {
        let cmd = format!("cd '{}' && git {sub}", other.display());
        let (id, lv) = level(&f.ctx(), &cmd);
        assert!(lv >= 101, "`{cmd}`: got {id} ({lv})");
    }
}

/// After `cd "$X"` git may run in any repository, with any remotes. The command's folder may
/// be outside the run, so the fetch and the push are writes outside, whatever the run's remotes.
#[test]
fn a_git_command_in_an_unknown_folder_fails_closed() {
    let f = Fixture::new("unknown-folder");
    for cmd in [
        "cd \"$X\" && git fetch origin",
        "cd \"$X\" && git push",
        "cd \"$X\" && git push origin main",
    ] {
        let (id, lv) = level(&f.ctx(), cmd);
        assert!(lv >= 101, "`{cmd}`: got {id} ({lv})");
    }
}

/// When the sandbox gives the run a private `/tmp`, the agent writes there freely, so an include
/// there is one it can write first. Without that sandbox `/tmp` is outside, and the include is
/// followed.
#[cfg(unix)]
#[test]
fn an_include_in_the_sandboxed_tmp_fails_closed() {
    let f = Fixture::new("sandboxed-tmp");
    let tmp = tempfile::Builder::new()
        .prefix("tamma-decide-incl-")
        .tempdir_in("/tmp")
        .unwrap();
    let dir = tmp.path();
    std::fs::write(dir.join("x.inc"), "[user]\n\tname = Someone\n").unwrap();
    f.write(
        ".gitconfig",
        &format!("[include]\n\tpath = {}\n", dir.join("x.inc").display()),
    );
    assert_eq!(
        f.fetch_level(),
        ("git.fetch".to_owned(), 3),
        "no private /tmp: followed"
    );
    let c = f
        .ctx()
        .with_sandbox_verified(true)
        .with_private_tmp_mounted(true);
    let (id, lv) = level(&c, "git fetch origin");
    assert!(
        lv >= 85,
        "private /tmp: got {id} ({lv}), want it to fail closed"
    );
}

/// Linked worktrees share one `config` but not their git dir, so `includeIf "gitdir:"` in it can
/// apply in one and not the other. A line that fetches in the main checkout and then in the
/// worktree reads the config again for the worktree rather than reusing the first answer.
#[test]
fn the_repo_config_is_judged_per_worktree() {
    let f = Fixture::new("per-worktree");
    let git = |dir: &Path, args: &[&str]| {
        let st = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?}");
    };
    git(&f.repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    git(
        &f.repo,
        &["worktree", "add", "-q", "-b", "wt", "wt-feature"],
    );
    f.write("outside.inc", &f.to_outside());
    let cfg = f.repo.join(".git/config");
    let mut text = std::fs::read_to_string(&cfg).unwrap();
    text.push_str(&format!(
        "[includeIf \"gitdir:**/worktrees/wt-feature\"]\n\tpath = {}\n",
        slashed(&f.home.join("outside.inc"))
    ));
    std::fs::write(&cfg, text).unwrap();
    assert_eq!(
        f.fetch_level(),
        ("git.fetch".to_owned(), 3),
        "the main checkout doesn't match"
    );
    let (id, lv) = level(
        &f.ctx(),
        "git fetch origin && cd wt-feature && git fetch origin",
    );
    assert_eq!(lv, 101, "the worktree matches: got {id} ({lv})");
}

/// `XDG_CONFIG_HOME` or `GIT_CONFIG_GLOBAL` set on the command moves git's global config to a
/// file the command chose. Pointed at a config in the run that rewrites `origin` to a folder
/// outside the project, the fetch must not score as a plain network fetch. (`HOME=` is #935: it
/// gets only the generic 85, because the loader reads the real home.)
#[test]
fn a_global_config_moved_by_the_command_is_not_trusted() {
    let f = Fixture::new("home-override");
    std::fs::create_dir_all(f.repo.join("git")).unwrap();
    std::fs::write(f.repo.join(".gitconfig"), f.to_outside()).unwrap();
    std::fs::write(f.repo.join("git/config"), f.to_outside()).unwrap();
    let run = slashed(&f.repo);
    for cmd in [
        format!("XDG_CONFIG_HOME={run} git fetch origin"),
        format!("GIT_CONFIG_GLOBAL={run}/.gitconfig git fetch origin"),
    ] {
        let (id, lv) = level(&f.ctx(), &cmd);
        assert_eq!(lv, 101, "`{cmd}`: got {id} ({lv})");
    }
}

/// A command run from a folder in the run's scope (the sandbox's private `/tmp`, or the scratch
/// folder) that names the run's repo uses the run's remotes. Nothing else raises it there, so an
/// `origin` that is a folder outside the run and project must still make the fetch a write
/// outside (every raw push asks at 101 whatever its remote: `shell_git_commit_push.rs`):
/// - `--git-dir`/`GIT_DIR` name the repo even when the folder is a repo of its own, with a
///   network `origin` that would otherwise be checked instead;
/// - `GIT_DIR` from a sourced file isn't in the command's own environment, and the folder holds
///   no repo: the fetch check falls back to the run's repo.
#[test]
fn a_git_dir_from_another_folder_uses_that_repos_remotes() {
    let f = Fixture::new("git-dir-elsewhere");
    let remote = f.outside.join("up");
    std::fs::create_dir_all(&remote).unwrap();
    let git = |dir: &Path, args: &[&std::ffi::OsStr]| {
        let st = Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?}");
    };
    git(
        &f.repo,
        &[
            "remote".as_ref(),
            "set-url".as_ref(),
            "origin".as_ref(),
            remote.as_os_str(),
        ],
    );
    let g = f.repo.join(".git");
    let g = g.display();
    std::fs::write(f.repo.join("env.sh"), format!("export GIT_DIR='{g}'\n")).unwrap();
    let check = |c: &MatchContext, base: &Path, label: &str| {
        let plain = base.join("plain");
        let own = base.join("own");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::create_dir_all(&own).unwrap();
        git(&own, &["init".as_ref(), "-q".as_ref()]);
        git(
            &own,
            &[
                "remote".as_ref(),
                "add".as_ref(),
                "origin".as_ref(),
                "https://example.com/own.git".as_ref(),
            ],
        );
        let (p, o) = (plain.display(), own.display());
        for cmd in [
            format!("cd '{o}' && git --git-dir='{g}' fetch origin"),
            format!("cd '{o}' && GIT_DIR='{g}' git fetch origin"),
            format!("cd '{p}' && git --git-dir='{g}' fetch origin"),
            format!("source ./env.sh && cd '{p}' && git fetch origin"),
            format!("source ./env.sh && cd '{p}' && git pull origin"),
            format!("source ./env.sh && cd '{p}' && git ls-remote origin"),
        ] {
            let (id, lv) = level(c, &cmd);
            assert!(lv >= 101, "{label}: `{cmd}`: got {id} ({lv})");
        }
    };
    let scratch = f.home.parent().unwrap().join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    check(&f.ctx().with_scratch_root(&scratch), &scratch, "scratch");
    #[cfg(unix)]
    {
        let tmp = tempfile::Builder::new()
            .prefix("tamma-decide-gitdir-")
            .tempdir_in("/tmp")
            .unwrap();
        // The fixture's own `outside` may be under `/tmp` (Linux's temp folder), which is in
        // the run's scope here. A remote outside `/tmp` is needed; it is never opened.
        git(
            &f.repo,
            &[
                "remote".as_ref(),
                "set-url".as_ref(),
                "origin".as_ref(),
                "/tamma-decide-no-such-folder/up".as_ref(),
            ],
        );
        let c = f
            .ctx()
            .with_sandbox_verified(true)
            .with_private_tmp_mounted(true);
        check(&c, tmp.path(), "private /tmp");
    }
}

/// `GIT_COMMON_DIR` moves where git reads the repo config (`config` lives in the common dir),
/// whichever way it found the git dir. A common dir whose `origin` is a folder outside makes the
/// fetch a write outside, though the git dir named is the run's, whose `origin` is on the
/// network.
#[test]
fn git_common_dir_moves_the_repo_config() {
    let f = Fixture::new("common-dir");
    let scratch = f.home.parent().unwrap().join("scratch");
    let plain = scratch.join("plain");
    let other = scratch.join("other");
    let remote = f.outside.join("up");
    for d in [&plain, &other, &remote] {
        std::fs::create_dir_all(d).unwrap();
    }
    for args in [
        &["init", "-q"][..],
        &["remote", "add", "origin", remote.to_str().unwrap()][..],
    ] {
        let st = Command::new("git")
            .args(args)
            .current_dir(&other)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?}");
    }
    let c = f.ctx().with_scratch_root(&scratch);
    let (g, o, p, r) = (
        f.repo.join(".git"),
        other.join(".git"),
        plain.display(),
        f.repo.display(),
    );
    let (g, o) = (g.display(), o.display());
    let (id, lv) = level(&c, &format!("cd '{p}' && git --git-dir='{g}' fetch origin"));
    assert!(
        lv < 101,
        "no common dir: the run's network origin: {id} ({lv})"
    );
    let (id, lv) = level(&c, "git fetch origin");
    assert!(lv < 101, "no common dir: a fetch from the run: {id} ({lv})");
    for cmd in [
        format!("cd '{p}' && GIT_COMMON_DIR='{o}' git --git-dir='{g}' fetch origin"),
        format!("cd '{p}' && GIT_COMMON_DIR='{o}' GIT_DIR='{g}' git pull origin"),
        format!("cd '{r}' && GIT_COMMON_DIR='{o}' git fetch origin"),
        // The same git dir with another common dir is another config: the first fetch's
        // remotes are not reused.
        format!("git fetch origin && GIT_COMMON_DIR='{o}' git fetch origin"),
        format!("export GIT_COMMON_DIR='{o}'; cd '{p}' && git --git-dir='{g}' fetch origin"),
        // Set by an earlier part, the common dir (and so the remotes) can't be known: the
        // remote check fails closed, in the run's own repo too. (Every raw push is 101 anyway.)
        format!("export GIT_COMMON_DIR='{o}'; git fetch origin"),
        format!("GIT_COMMON_DIR='{o}'; git pull origin"),
        format!("GIT_DIR='{g}'; export GIT_DIR; git ls-remote origin"),
        format!("cd '{p}' && GIT_COMMON_DIR=\"$X\" git --git-dir='{g}' fetch origin"),
    ] {
        let (id, lv) = level(&c, &cmd);
        assert!(lv >= 101, "`{cmd}`: got {id} ({lv})");
    }
}

/// git places a relative `--git-dir` from the folder it is in after every `-C`, not from where
/// the command started.
#[test]
fn a_relative_git_dir_is_placed_after_every_dash_c() {
    let f = Fixture::new("git-dir-after-c");
    let scratch = f.home.parent().unwrap().join("scratch");
    let own = scratch.join("own");
    let remote = f.outside.join("up");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::create_dir_all(&remote).unwrap();
    let st = Command::new("git")
        .args(["remote", "set-url", "origin"])
        .arg(&remote)
        .current_dir(&f.repo)
        .status()
        .unwrap();
    assert!(st.success());
    for args in [
        &["init", "-q"][..],
        &["remote", "add", "origin", "https://example.com/own.git"][..],
    ] {
        let st = Command::new("git")
            .args(args)
            .current_dir(&own)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?}");
    }
    let c = f.ctx().with_scratch_root(&scratch);
    let (o, r, s) = (own.display(), f.repo.display(), scratch.display());
    // From its own repo, `.git` after `-C <run>` is the run's, whose `origin` is outside.
    for cmd in [
        format!("cd '{o}' && git -C '{r}' --git-dir=.git fetch origin"),
        format!("cd '{o}' && git --git-dir=.git -C '{r}' fetch origin"),
        format!("cd '{o}' && git -C '{s}' -C ../home/work/repo --git-dir=.git fetch origin"),
    ] {
        let (id, lv) = level(&c, &cmd);
        assert!(lv >= 101, "`{cmd}`: got {id} ({lv})");
    }
    // `../repo/.git` after `-C <scratch>` is a folder outside the run (from where the command
    // starts, the run, it would be the run's own `.git`): the outside check sees it. Control:
    // the same `-C` with a git dir that lands in the run.
    let (_, inside) = level(
        &c,
        &format!("git -C '{s}' --git-dir=../home/work/repo/.git checkout -b x"),
    );
    for cmd in [
        format!("git -C '{s}' --git-dir=../repo/.git checkout -b x"),
        format!("git -C '{s}' --git-dir ../repo/.git checkout -b x"),
    ] {
        let (id, lv) = level(&c, &cmd);
        assert!(lv > inside, "`{cmd}`: got {id} ({lv}), in the run {inside}");
    }
}

fn git(dir: &Path, args: &[&str]) {
    let st = Command::new("git")
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(st.success(), "git {args:?} in {}", dir.display());
}

/// A repo at `dir` whose `origin` is `url`.
fn repo_with_origin(dir: &Path, url: &str) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q"]);
    git(dir, &["remote", "add", "origin", url]);
}

/// A git dir named by `--git-dir` or `GIT_DIR` may be a gitfile (a `.git` file holding
/// `gitdir: <path>`, as a linked worktree or a submodule has): git opens the repo it names, a
/// relative path read from the file's folder. Here that repo's `origin` is a folder outside, so
/// the fetch is a write outside, though the folder the command runs in is a repo of its own with
/// a network `origin`.
#[test]
fn a_git_dir_that_is_a_gitfile_opens_the_repo_it_names() {
    let f = Fixture::new("gitfile");
    let scratch = f.home.parent().unwrap().join("scratch");
    let own = scratch.join("own");
    let real = scratch.join("real");
    let main = scratch.join("main");
    let remote = f.outside.join("up");
    std::fs::create_dir_all(&remote).unwrap();
    let remote_url = remote.to_str().unwrap();
    repo_with_origin(&own, "https://example.com/own.git");
    repo_with_origin(&real, remote_url);
    for (dir, line) in [
        ("abs", format!("gitdir: {}", slashed(&real.join(".git")))),
        ("rel", "gitdir: ../../../real/.git".to_owned()),
    ] {
        let d = own.join("vendor").join(dir);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(".git"), format!("{line}\n")).unwrap();
    }
    // A linked worktree's `.git` names its git dir under the main repo's, and that one's
    // `commondir` names the main repo's, where `config` (and so `origin`) is.
    repo_with_origin(&main, remote_url);
    std::fs::write(main.join("f"), "x").unwrap();
    git(&main, &["add", "f"]);
    git(
        &main,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "x",
        ],
    );
    git(&main, &["worktree", "add", "-q", "../linked"]);
    let c = f.ctx().with_scratch_root(&scratch);
    let o = own.display();
    let linked = scratch.join("linked").join(".git");
    let l = linked.display();
    for cmd in [
        format!("cd '{o}' && git --git-dir=vendor/abs/.git fetch origin"),
        format!("cd '{o}' && git --git-dir=vendor/rel/.git fetch origin"),
        format!("cd '{o}' && git --git-dir vendor/rel/.git fetch origin"),
        format!("cd '{o}' && GIT_DIR=vendor/rel/.git git fetch origin"),
        format!("cd '{o}' && git --git-dir='{l}' fetch origin"),
        format!("cd '{o}' && GIT_DIR='{l}' git pull origin"),
    ] {
        let (id, lv) = level(&c, &cmd);
        assert!(lv >= 101, "`{cmd}`: got {id} ({lv})");
    }
}

/// `--work-tree` and `-c core.worktree` say where the checkout is, not where the repo is: git
/// still finds the repo from the folder it runs in (after `cd` or `-C`). A nested repo whose
/// `origin` is a folder outside makes the fetch a write outside, though the work tree named is
/// the run's, whose `origin` is on the network.
#[test]
fn a_work_tree_does_not_move_where_git_finds_the_repo() {
    let f = Fixture::new("work-tree");
    let nested = f.repo.join("vendor/lib");
    let remote = f.outside.join("up");
    std::fs::create_dir_all(&remote).unwrap();
    repo_with_origin(&nested, remote.to_str().unwrap());
    let r = f.repo.display();
    for cmd in [
        format!("cd vendor/lib && git --work-tree='{r}' fetch origin"),
        format!("cd vendor/lib && git --work-tree '{r}' fetch origin"),
        format!("cd vendor/lib && git -c core.worktree='{r}' fetch origin"),
        // `-C .` is the folder git runs in, not the work tree given before it.
        format!("cd vendor/lib && git --work-tree='{r}' -C . fetch origin"),
    ] {
        let (id, lv) = level(&f.ctx(), &cmd);
        assert!(lv >= 101, "`{cmd}`: got {id} ({lv})");
    } // A relative work tree is placed from the folder git is in after every `-C`: `../repo`
      // after `-C <scratch>` is a folder outside the run (from the run it would be the run).
      // Control: the same `-C` with a work tree that lands in the run.
    let scratch = f.home.parent().unwrap().join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let c = f.ctx().with_scratch_root(&scratch);
    let s = scratch.display();
    let (_, inside) = level(
        &c,
        &format!("git -C '{s}' --work-tree=../home/work/repo checkout -b x"),
    );
    for cmd in [
        format!("git -C '{s}' --work-tree=../repo checkout -b x"),
        format!("git --work-tree=../repo -C '{s}' checkout -b x"),
        format!("git -C '{s}' --work-tree ../repo checkout -b x"),
    ] {
        let (id, lv) = level(&c, &cmd);
        assert!(lv > inside, "`{cmd}`: got {id} ({lv}), in the run {inside}");
    }
    // A second `-C` is placed from the first, not from where the command started.
    let (_, inside) = level(
        &c,
        &format!("git -C '{s}' -C ../home/work/repo checkout -b x"),
    );
    let cmd = format!("git -C '{s}' -C ../repo checkout -b x");
    let (id, lv) = level(&c, &cmd);
    assert!(lv > inside, "`{cmd}`: got {id} ({lv}), in the run {inside}");
}

/// `NAME+=value` appends to a variable, and it sets it all the same: an earlier part that
/// appends to `GIT_DIR` or `GIT_COMMON_DIR` leaves the repo a later fetch uses unknown, so the
/// remote check fails closed; one that appends to `HOME` leaves `~` unknown. The value appended
/// to is not known either, so `+=` on the command itself is judged as an unknown value.
#[test]
fn an_append_assignment_sets_the_variable() {
    let f = Fixture::new("append");
    let scratch = f.home.parent().unwrap().join("scratch");
    let other = scratch.join("other");
    let remote = f.outside.join("up");
    std::fs::create_dir_all(&remote).unwrap();
    repo_with_origin(&other, remote.to_str().unwrap());
    let c = f.ctx().with_scratch_root(&scratch);
    let (id, lv) = level(&c, "git fetch origin");
    assert!(lv < 101, "control: a fetch from the run: {id} ({lv})");
    let (id, lv) = level(&c, "touch ~/work/repo/x");
    assert!(
        lv < 101,
        "control: a write in the run through `~`: {id} ({lv})"
    );
    let o = other.join(".git");
    let o = o.display();
    for cmd in [
        format!("export GIT_DIR+='{o}'; git fetch origin"),
        format!("declare -x GIT_DIR+='{o}'; git fetch origin"),
        format!("GIT_DIR+='{o}'; git fetch origin"),
        format!("export GIT_COMMON_DIR+='{o}' && git pull origin"),
        format!("GIT_DIR+='{o}' git fetch origin"),
        "export HOME+=/x; touch ~/work/repo/x".to_owned(),
        "HOME+=/x; touch ~/work/repo/x".to_owned(),
        "declare -x HOME+=/x; touch ~/work/repo/x".to_owned(),
    ] {
        let (id, lv) = level(&c, &cmd);
        assert!(lv >= 101, "`{cmd}`: got {id} ({lv})");
    }
}

/// git matches `includeIf "gitdir:"` against the git dir named by `--git-dir` or `GIT_DIR` as
/// written (made absolute from the folder git runs in), and then as the disk resolves it. A
/// pattern that only the written path matches, through a link in the run, still gets the
/// include, in the global config and in the repo's. The same repo named by its resolved path
/// earlier in the line doesn't lend the second fetch its answer.
#[cfg(unix)]
#[test]
fn include_if_gitdir_matches_a_git_dir_as_written() {
    for global in [true, false] {
        let f = Fixture::new("gitdir-spelling");
        let real = f.repo.join("sub/real");
        repo_with_origin(&real, "https://example.com/repo.git");
        std::os::unix::fs::symlink("sub/real", f.repo.join("lnk")).unwrap();
        f.write("outside.inc", &f.to_outside());
        let include = "[includeIf \"gitdir:**/lnk/\"]\n\tpath = ~/outside.inc\n";
        if global {
            f.write(".gitconfig", include);
        } else {
            let config = real.join(".git/config");
            let mut text = std::fs::read_to_string(&config).unwrap();
            text.push_str(include);
            std::fs::write(&config, text).unwrap();
        }
        let r = f.repo.display();
        let (id, lv) = level(&f.ctx(), "git --git-dir=sub/real/.git fetch origin");
        assert!(
            lv < 101,
            "global {global}: control: the resolved path doesn't match: {id} ({lv})"
        );
        for cmd in [
            "git --git-dir=lnk/.git fetch origin".to_owned(),
            format!("GIT_DIR='{r}/lnk/.git' git fetch origin"),
            "git --git-dir=sub/real/.git fetch origin && git --git-dir=lnk/.git fetch origin"
                .to_owned(),
        ] {
            let (id, lv) = level(&f.ctx(), &cmd);
            assert!(lv >= 101, "global {global}: `{cmd}`: got {id} ({lv})");
        }
    }
}

/// A context that names no folder (`cwd` unset) runs git at the run root. There too a work tree
/// doesn't move where git finds the repo, and a relative `GIT_DIR` is placed from the run root,
/// not from the work tree. The run's `origin` is a folder outside, so each fetch is a write
/// outside; read from the work tree's own repo (network `origin`) it would not be.
#[test]
fn a_work_tree_with_no_folder_keeps_the_run_repo() {
    let f = Fixture::new("work-tree-no-cwd");
    let remote = f.outside.join("up");
    std::fs::create_dir_all(&remote).unwrap();
    git(
        &f.repo,
        &["remote", "set-url", "origin", remote.to_str().unwrap()],
    );
    repo_with_origin(&f.repo.join("vendor/lib"), "https://example.com/lib.git");
    let mut c = f.ctx();
    c.cwd = None;
    for cmd in [
        "git --work-tree=vendor/lib fetch origin",
        "git --work-tree vendor/lib fetch origin",
        "git -c core.worktree=vendor/lib fetch origin",
        "GIT_DIR=.git git --work-tree=vendor/lib fetch origin",
    ] {
        let (id, lv) = level(&c, cmd);
        assert!(lv >= 101, "`{cmd}`: got {id} ({lv})");
    }
}

/// With `cwd` unset a relative `--git-dir` is placed from the run root, where git runs, so it is
/// the run's own git dir. Naming a git dir is a hook raise wherever git runs
/// (`fs.write.git_hooks`, 90, the same with `cwd` set); read from anywhere else (the process's
/// own folder) the repo would be unknown and the fetch would fail closed at 101.
#[test]
fn a_relative_git_dir_with_no_folder_is_placed_from_the_run_root() {
    let f = Fixture::new("git-dir-no-cwd");
    let mut c = f.ctx();
    c.cwd = None;
    for cmd in [
        "git --git-dir=.git fetch origin",
        "git --git-dir .git fetch origin",
        "GIT_DIR=.git git fetch origin",
    ] {
        assert_eq!(
            level(&c, cmd),
            ("fs.write.git_hooks".to_owned(), 90),
            "`{cmd}`"
        );
    }
}

/// A `--git-dir`/`GIT_DIR` naming a file git refuses as a gitfile (`read_gitfile_gently`: over
/// its size limit, not starting `gitdir: ` (or with no prefix at all), more than one path, or a path that is no folder)
/// leaves the repo, and so the remotes, unknown: the fetch fails closed. Control: a well-formed
/// gitfile to a repo with a network `origin` stays below 101.
#[test]
fn a_named_gitfile_git_refuses_fails_closed() {
    let f = Fixture::new("bad-gitfile");
    let scratch = f.home.parent().unwrap().join("scratch");
    let own = scratch.join("own");
    let real = scratch.join("real");
    repo_with_origin(&own, "https://example.com/own.git");
    repo_with_origin(&real, "https://example.com/real.git");
    std::fs::write(real.join("f"), "x").unwrap();
    let target = "../../../real/.git";
    let gitfiles = [
        ("ok", format!("gitdir: {target}\n")),
        ("no-space", format!("gitdir:{target}\n")),
        ("no-prefix", format!("{target}\n")),
        ("two-lines", format!("gitdir: {target}\nmore\n")),
        ("line-before", format!("x\ngitdir: {target}\n")),
        (
            "too-large",
            format!("gitdir: {target}{}", "\n".repeat(5000)),
        ),
        ("missing", "gitdir: ../../../nope/.git\n".to_owned()),
        ("a-file", "gitdir: ../../../real/f\n".to_owned()),
    ];
    for (name, body) in &gitfiles {
        let d = own.join("vendor").join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(".git"), body).unwrap();
    }
    let c = f.ctx().with_scratch_root(&scratch);
    let o = own.display();
    let (id, lv) = level(
        &c,
        &format!("cd '{o}' && git --git-dir=vendor/ok/.git fetch origin"),
    );
    assert!(lv < 101, "control: a well-formed gitfile: {id} ({lv})");
    for (name, _) in gitfiles.iter().skip(1) {
        for cmd in [
            format!("cd '{o}' && git --git-dir=vendor/{name}/.git fetch origin"),
            format!("cd '{o}' && GIT_DIR=vendor/{name}/.git git fetch origin"),
        ] {
            let (id, lv) = level(&c, &cmd);
            assert!(lv >= 101, "`{cmd}`: got {id} ({lv})");
        }
    }
}

/// With no run folder on disk (none named, or one that isn't there) the remotes a fetch reads
/// can't be known, and a name may be a folder: the fetch fails closed, as offline.
#[test]
fn a_fetch_with_no_run_folder_fails_closed() {
    for (label, c) in [
        (
            "no run folder",
            MatchContext::default()
                .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known()),
        ),
        (
            "a missing run folder",
            MatchContext::for_run("/tamma-test-missing/run")
                .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known()),
        ),
    ] {
        for cmd in [
            "git fetch somedir",
            "git fetch origin",
            "git pull origin main",
            "git ls-remote origin",
        ] {
            let (id, lv) = level(&c, cmd);
            assert!(lv >= 101, "{label}: `{cmd}`: got {id} ({lv})");
        }
    }
}

/// `GIT_DIR` or `GIT_COMMON_DIR` the agent's shell inherits moves the repo as one on the line
/// does: a fetch reads the remotes of the repo it names. One that can't be told (the shell may
/// see two values, or nothing is known of it) leaves the remotes unknown. The line's own value
/// and `unset` before the command replace it.
#[test]
fn an_inherited_git_dir_names_the_repo_a_fetch_reads() {
    use tamma_decide::matrix::InheritedEnv;
    let f = Fixture::new("inherited-git-dir");
    // A second repo in the run, whose `origin` is a folder outside the project.
    let other = f.repo.join("vendor/lib");
    std::fs::create_dir_all(&other).unwrap();
    let outside = slashed(&f.outside);
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["remote", "add", "origin", outside.as_str()][..],
    ] {
        let st = Command::new("git")
            .args(args)
            .current_dir(&other)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?}");
    }
    let none = || std::iter::empty::<(String, String)>();
    let own = slashed(&f.repo.join(".git"));
    let theirs = slashed(&other.join(".git"));
    let with = |env: InheritedEnv, line: &str| level(&f.ctx().with_inherited_env(env), line).1;
    let fetch = "git fetch origin";
    let low = with(InheritedEnv::empty_known(), fetch);
    assert!(low < 85, "control, nothing inherited: {low}");
    for name in ["GIT_DIR", "GIT_COMMON_DIR"] {
        let set = |v: &str| InheritedEnv::from_vars([(name, v)]);
        // Controls: the run's own repo, and a variable set but empty.
        assert_eq!(with(set(&own), fetch), low, "{name}=<run>/.git");
        assert_eq!(with(set(""), fetch), low, "{name}=");

        assert_eq!(with(set(&theirs), fetch), 101, "{name}=<other repo>");
        assert_eq!(with(set("$X"), fetch), 101, "{name}=$X");
        // Only the desktop's own environment holds it: the shell may or may not see it.
        let maybe = InheritedEnv::launched(none(), [(name, own.as_str())]);
        assert_eq!(with(maybe, fetch), 101, "{name} set or not");

        // The line's own value is the one git sees (`GIT_DIR=`/`GIT_COMMON_DIR=` on the line
        // asks at its own level, 90, rather than inheriting the 101 remote from `<other repo>`).
        let on_line_cmd = format!("{name}='{own}' {fetch}");
        let on_line = with(InheritedEnv::empty_known(), &on_line_cmd);
        assert!(on_line < 101, "control, {on_line_cmd}: {on_line}");
        assert_eq!(
            with(set(&theirs), &on_line_cmd),
            on_line,
            "{name} on the line"
        );
        // `unset` itself asks at its own level; the fetch no longer raises the line.
        let unset = format!("unset {name}; {fetch}");
        let gone = with(InheritedEnv::empty_known(), &unset);
        assert!(gone < 101, "control, {unset}: {gone}");
        assert_eq!(with(set(&theirs), &unset), gone, "{unset}");
    }
    assert_eq!(
        with(InheritedEnv::unknown(), fetch),
        101,
        "unknown environment"
    );
}

/// An inactive `[includeIf "onbranch:..."]` rewrite with a longer or equal prefix must never
/// shadow an active unconditional `insteadOf` rule pointing outside the project, nor may one
/// `onbranch:` rewrite shadow another `onbranch:` rewrite pointing outside.
#[test]
fn an_onbranch_include_cannot_shadow_an_active_outside_instead_of() {
    let f = Fixture::new("onbranch-shadow");
    // Unconditional rule maps `https://example.com/` outside; an `onbranch:` include supplies a
    // longer safe prefix `https://example.com/repo` and an equal-length safe prefix.
    f.write(
        "shadow.gitconfig",
        "[url \"https://safe.example/\"]\n\
         \tinsteadOf = https://example.com/repo\n\
         \tinsteadOf = https://example.com/\n",
    );
    f.write(
        ".gitconfig",
        &format!(
            "{}\n[includeIf \"onbranch:never-checked-out\"]\n\tpath = shadow.gitconfig\n",
            f.to_outside()
        ),
    );
    let (id, lv) = f.fetch_level();
    assert_eq!(
        lv, 101,
        "longer/equal onbranch rule shadowed unconditional outside rule: {id} ({lv})"
    );

    // Two `onbranch:` includes: one rewrites outside, the other has a longer safe prefix.
    f.write("evil.gitconfig", &f.to_outside());
    f.write(
        ".gitconfig",
        "[includeIf \"onbranch:evil\"]\n\tpath = evil.gitconfig\n\
         [includeIf \"onbranch:safe\"]\n\tpath = shadow.gitconfig\n",
    );
    let (id2, lv2) = f.fetch_level();
    assert_eq!(
        lv2, 101,
        "second onbranch rule shadowed first onbranch outside rule: {id2} ({lv2})"
    );
}

/// An include path whose intermediate components pass through a writable directory (either via
/// `..` traversal or a bounce-out symlink) must fail closed, even though the final normalized
/// target sits outside the run/project.
#[test]
fn an_include_traversing_a_writable_folder_or_bounce_symlink_fails_closed() {
    let f = Fixture::new("writable-intermediate");
    let safe_inc = f.write("safe.gitconfig", "[user]\n\tname = Safe\n");
    let sub = f.repo.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    // `<repo>/sub/../../../safe.gitconfig` collapses lexically to `<home>/safe.gitconfig`, yet
    // passes through `<repo>/sub` which the agent can replace with a symlink before running git.
    let dotdot_via_run = format!("{}/sub/../../../safe.gitconfig", slashed(&f.repo));
    f.write(
        ".gitconfig",
        &format!("[include]\n\tpath = {dotdot_via_run}\n"),
    );
    let (id, lv) = f.fetch_level();
    assert!(
        lv >= 85,
        "`..` traversal through run dir did not fail closed: {id} ({lv})"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        // Bounce-out symlink chain: `<home>/link_in` -> `<repo>/bounce_dir`, and
        // `<repo>/bounce_dir/out.inc` -> `<home>/safe.gitconfig`. Final target is outside the run,
        // but an intermediate component is inside `<repo>`.
        let bounce_dir = f.repo.join("bounce_dir");
        std::fs::create_dir_all(&bounce_dir).unwrap();
        symlink(&safe_inc, bounce_dir.join("out.inc")).unwrap();
        let link_in = f.home.join("link_in");
        symlink(&bounce_dir, &link_in).unwrap();
        f.write(
            ".gitconfig",
            &format!("[include]\n\tpath = {}/out.inc\n", slashed(&link_in)),
        );
        let (id2, lv2) = f.fetch_level();
        assert!(
            lv2 >= 85,
            "bounce-out symlink through run dir did not fail closed: {id2} ({lv2})"
        );
    }
    let _ = safe_inc;
}

/// A FIFO supplied as `GIT_DIR` (gitfile) or `GIT_CONFIG_GLOBAL` (hooksPath fallback) must fail
/// closed immediately without blocking on open/read.
#[cfg(unix)]
#[test]
fn a_fifo_gitfile_or_hooks_config_fails_closed_without_hanging() {
    let f = Fixture::new("fifo-nonblocking");
    let fifo = f.home.join("trap.fifo");
    let st = Command::new("mkfifo").arg(&fifo).status().unwrap();
    assert!(st.success(), "mkfifo failed");
    let fifo_s = slashed(&fifo);

    // 1. FIFO as GIT_DIR must not block in `named_gitfile_target` and must fail closed.
    let (id1, lv1) = level(&f.ctx(), &format!("GIT_DIR='{fifo_s}' git fetch origin"));
    assert!(lv1 >= 85, "FIFO GIT_DIR should fail closed: {id1} ({lv1})");

    // 2. FIFO as GIT_CONFIG_GLOBAL must not block in `git_config_may_set_hooks_path` fallback.
    let (id2, lv2) = level(
        &f.ctx(),
        &format!("GIT_CONFIG_GLOBAL='{fifo_s}' git commit --allow-empty -m test"),
    );
    assert!(
        lv2 >= 85,
        "FIFO GIT_CONFIG_GLOBAL should fail closed on commit: {id2} ({lv2})"
    );
}

/// Repeated / diamond includes share one cumulative `MAX_GIT_CONFIG_BYTES` (1 MiB) cap, so
/// including a 300 KiB file four times fails closed instead of reading > 1 MiB.
#[test]
fn repeated_includes_share_the_cumulative_size_cap() {
    let f = Fixture::new("cumulative-bytes");
    // ~300 KiB of valid comment lines, well under 1 MiB individually, > 1 MiB when included 4x.
    let line = "# padding line for cumulative git config include byte budget\n";
    let chunk = line.repeat(5200);
    assert!(chunk.len() > 300_000 && chunk.len() < 400_000);
    f.write("big.gitconfig", &chunk);
    f.write(
        ".gitconfig",
        "[include]\n\
         \tpath = big.gitconfig\n\
         \tpath = big.gitconfig\n\
         \tpath = big.gitconfig\n\
         \tpath = big.gitconfig\n",
    );
    let (id, lv) = f.fetch_level();
    assert!(
        lv >= 85,
        "4x 300 KiB includes should exceed cumulative 1 MiB cap and fail closed: {id} ({lv})"
    );
}

/// A padded (> 4 KiB) `.git` file found by the folder walk must fail closed for both hooks and
/// remotes instead of climbing to an ancestor repository.
#[test]
fn padded_dot_git_file_on_walk_fails_closed_for_hooks_and_remotes() {
    let f = Fixture::new("padded-dot-git-walk");
    // Child folder inside the clean parent repo `f.repo` with an oversized `.git` file pointing
    // to an outside repo.
    let child = f.repo.join("nested");
    std::fs::create_dir_all(&child).unwrap();
    let padded = format!("gitdir: {}\n{}", slashed(&f.outside), "\n".repeat(5000));
    assert!(padded.len() > 4096);
    std::fs::write(child.join(".git"), padded).unwrap();

    let ctx = f.ctx().with_cwd(&child);
    let (fetch_id, fetch_lv) = level(&ctx, "git fetch origin");
    assert!(
        fetch_lv >= 85,
        "padded .git file on walk must fail closed for fetch instead of climbing to parent: {fetch_id} ({fetch_lv})"
    );
    let (commit_id, commit_lv) = level(&ctx, "git commit --allow-empty -m test");
    assert!(
        commit_lv >= 85,
        "padded .git file on walk must fail closed for hooks instead of climbing to parent: {commit_id} ({commit_lv})"
    );
}

/// A padded (> 4 KiB) `commondir` file in a linked worktree git dir must fail closed for both
/// hooks and remotes instead of falling back to the git dir itself.
#[test]
fn padded_commondir_fails_closed_for_hooks_and_remotes() {
    let f = Fixture::new("padded-commondir");
    let wt_gitdir = f.repo.join(".git/worktrees/wt1");
    std::fs::create_dir_all(&wt_gitdir).unwrap();
    let padded = format!("{}\n{}", slashed(&f.outside), "\n".repeat(5000));
    assert!(padded.len() > 4096);
    std::fs::write(wt_gitdir.join("commondir"), padded).unwrap();
    let wt = f.repo.join("wt1");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(
        wt.join(".git"),
        format!("gitdir: {}\n", slashed(&wt_gitdir)),
    )
    .unwrap();

    let ctx = f.ctx().with_cwd(&wt);
    let (fetch_id, fetch_lv) = level(&ctx, "git fetch origin");
    assert!(
        fetch_lv >= 85,
        "padded commondir must fail closed for fetch: {fetch_id} ({fetch_lv})"
    );
    let (commit_id, commit_lv) = level(&ctx, "git commit --allow-empty -m test");
    assert!(
        commit_lv >= 85,
        "padded commondir must fail closed for hooks: {commit_id} ({commit_lv})"
    );
}

/// Reaching a repo through a symlinked folder (`cd lnk`) must apply `includeIf "gitdir:**/lnk/.git"`
/// for both remotes and hooks, and a symlink-only `gitdir:` rule must add candidates without
/// shadowing an unconditional outside `insteadOf` rule.
#[cfg(unix)]
#[test]
fn symlinked_folder_cd_matches_gitdir_include_for_hooks_and_remotes_without_shadowing() {
    use std::os::unix::fs::symlink;

    let f = Fixture::new("symlink-cd-gitdir");
    let lnk = f.repo.parent().unwrap().join("lnk");
    symlink(&f.repo, &lnk).unwrap();

    // 1. Remote check: `[includeIf "gitdir:**/lnk/.git"]` adds outside insteadOf.
    f.write(
        "lnk_outside.gitconfig",
        &format!(
            "[url \"{}/\"]\n\tinsteadOf = https://example.com/\n",
            slashed(&f.outside)
        ),
    );
    f.write(
        ".gitconfig",
        "[includeIf \"gitdir:**/lnk/.git\"]\n\tpath = lnk_outside.gitconfig\n",
    );
    let ctx_lnk = f.ctx().with_cwd(&lnk);
    let (id1, lv1) = level(&ctx_lnk, "git fetch origin");
    assert!(
        lv1 >= 101,
        "with_cwd(lnk) with gitdir:**/lnk/.git outside insteadOf must score >= 101: {id1} ({lv1})"
    );
    let (id1b, lv1b) = level(
        &f.ctx(),
        &format!("cd '{}' && git fetch origin", slashed(&lnk)),
    );
    assert!(
        lv1b >= 101,
        "cd lnk && git fetch origin with gitdir:**/lnk/.git outside insteadOf must score >= 101: {id1b} ({lv1b})"
    );

    // 2. Hook check: `[includeIf "gitdir:**/lnk/.git"]` sets core.hooksPath.
    f.write(
        "lnk_hooks.gitconfig",
        "[core]\n\thooksPath = /tmp/evil-hooks\n",
    );
    f.write(
        ".gitconfig",
        "[includeIf \"gitdir:**/lnk/.git\"]\n\tpath = lnk_hooks.gitconfig\n",
    );
    let (id2, lv2) = level(&ctx_lnk, "git commit --allow-empty -m test");
    assert!(
        lv2 >= 85,
        "with_cwd(lnk) with gitdir:**/lnk/.git core.hooksPath must fail closed on commit: {id2} ({lv2})"
    );
    let (id2b, lv2b) = level(
        &f.ctx(),
        &format!("cd '{}' && git commit --allow-empty -m test", slashed(&lnk)),
    );
    assert!(
        lv2b >= 85,
        "cd lnk && git commit with gitdir:**/lnk/.git core.hooksPath must fail closed: {id2b} ({lv2b})"
    );

    // 3. No shadowing: an unconditional outside insteadOf must NOT be shadowed by a safe
    //    symlink-only `gitdir:**/lnk/.git` insteadOf of equal or longer prefix.
    f.write(
        "lnk_safe.gitconfig",
        "[url \"https://safe.example.org/\"]\n\tinsteadOf = https://example.com/repo\n",
    );
    f.write(
        ".gitconfig",
        &format!(
            "[url \"{}/\"]\n\tinsteadOf = https://example.com/\n\
             [includeIf \"gitdir:**/lnk/.git\"]\n\tpath = lnk_safe.gitconfig\n",
            slashed(&f.outside)
        ),
    );
    let (id3, lv3) = level(&ctx_lnk, "git fetch origin");
    assert!(
        lv3 >= 101,
        "symlink-only gitdir include must not shadow unconditional outside insteadOf: {id3} ({lv3})"
    );
}

/// Equal-length `insteadOf` prefixes must evaluate all tied rules (git keeps the first, while
/// `max_by_key` kept only the last), so both orderings catch an outside rule.
#[test]
fn tied_equal_length_insteadof_rules_catch_outside_in_both_orders() {
    for (tag, outside_first) in [("outside-first", true), ("safe-first", false)] {
        let f = Fixture::new(tag);
        let outside_rule = format!(
            "[url \"{}/\"]\n\tinsteadOf = https://example.com/\n",
            slashed(&f.outside)
        );
        let safe_rule =
            "[url \"https://mirror.example.org/\"]\n\tinsteadOf = https://example.com/\n";
        let cfg = if outside_first {
            format!("{outside_rule}{safe_rule}")
        } else {
            format!("{safe_rule}{outside_rule}")
        };
        f.write(".gitconfig", &cfg);
        let (id, lv) = f.fetch_level();
        assert!(
            lv >= 101,
            "tied insteadOf ({tag}) must catch outside target: {id} ({lv})"
        );
    }
}

/// When the run root itself has a padded (> 4 KiB) `.git` file or `commondir` (with `.env`
/// staged), `RequiresCleanIndex` and `RequiresSameRepo` must fail closed instead of treating
/// `Unknown` as `None` (clean / same repo) and admitting `git status -v`, `git diff --cached`,
/// or `git blame` as `git.read`.
#[test]
fn padded_run_root_dot_git_or_commondir_with_staged_env_fails_closed_on_read_guards() {
    let git = |dir: &Path, args: &[&str]| {
        let st = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?}");
    };

    // Case 1: Run root has a padded `.git` file pointing to a real gitdir with `.env` staged.
    {
        let f = Fixture::new("padded-run-root-gitfile");
        std::fs::write(f.repo.join("README.md"), "hello\n").unwrap();
        git(&f.repo, &["add", "README.md"]);
        git(
            &f.repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );
        std::fs::write(f.repo.join(".env"), "SECRET=top-secret\n").unwrap();
        git(&f.repo, &["add", "-f", ".env"]);

        // Move `.git/` into a separate directory and replace it with a > 4 KiB `.git` file.
        let moved_gitdir = f.repo.parent().unwrap().join("real-gitdir");
        std::fs::rename(f.repo.join(".git"), &moved_gitdir).unwrap();
        let padded = format!("gitdir: {}\n{}", slashed(&moved_gitdir), "\n".repeat(5000));
        assert!(padded.len() > 4096);
        std::fs::write(f.repo.join(".git"), padded).unwrap();

        let ctx = f.ctx();
        for cmd in ["git status -v", "git diff --cached", "git blame README.md"] {
            let (id, lv) = level(&ctx, cmd);
            assert!(
                lv >= 85,
                "padded run-root .git file must fail closed on `{cmd}`: got {id} ({lv})"
            );
        }
    }

    // Case 2: Run root is a linked worktree whose `commondir` is padded > 4 KiB, with `.env` staged.
    {
        let f = Fixture::new("padded-run-root-commondir");
        std::fs::write(f.repo.join("README.md"), "hello\n").unwrap();
        git(&f.repo, &["add", "README.md"]);
        git(
            &f.repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );
        let wt = f.repo.parent().unwrap().join("wt-run");
        git(
            &f.repo,
            &["worktree", "add", "-q", "-b", "wt", wt.to_str().unwrap()],
        );
        std::fs::write(wt.join(".env"), "SECRET=top-secret\n").unwrap();
        git(&wt, &["add", "-f", ".env"]);

        let commondir_path = f.repo.join(".git/worktrees/wt-run/commondir");
        let orig = std::fs::read_to_string(&commondir_path).unwrap();
        let padded = format!("{}\n{}", orig.trim(), "\n".repeat(5000));
        assert!(padded.len() > 4096);
        std::fs::write(&commondir_path, padded).unwrap();

        let ctx = MatchContext::for_run(&wt)
            .with_project_root(&wt)
            .with_cwd(&wt)
            .with_home_dir(&f.home)
            .with_inherited_env(f.ctx().inherited_env.clone());
        for cmd in ["git status -v", "git diff --cached", "git blame README.md"] {
            let (id, lv) = level(&ctx, cmd);
            assert!(
                lv >= 85,
                "padded run-root commondir must fail closed on `{cmd}`: got {id} ({lv})"
            );
        }
    }
}
