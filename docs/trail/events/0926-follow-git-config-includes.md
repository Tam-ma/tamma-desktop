---
schema: 1
kind: pr
pr: 926
title: The remote URL and hook checks follow git config includes instead of failing closed on them
date: 2026-12-20
session: 4349cc90-abe9-410f-9013-d4ea8a4e1659
agent: claude-code
---

## What happened
The product rule is that a known action under the dial never asks, and the scorer fails closed
only when it really can't tell. Any `[include]`/`[includeIf]` broke that, even a missing include
in `~/.gitconfig`, in two independent places:
- The remote URL parser failed closed, so `git fetch`/`pull`/`ls-remote` scored 85.
- `git_hooks_present` treated any config text containing "include" as a possible
  `core.hooksPath` and raised every git form that may run a hook.

Both now follow includes as git does. That covers `include.path`, `includeIf` with `gitdir:`,
`gitdir/i:` and `onbranch:` (which applies whatever the branch), relative and `~/` paths,
depth 10, and a missing include skipped.
Includes share the deadline, the size cap and the entry cap. A config Tamma cannot follow
still fails closed, and the hook check then keeps its old text test.

## What we learned
- The first version fixed only the remote check, and the "plain include stays at 3" tests still
  got `git.fetch (85)`. That level came from the hook check, not the remote check: the two read
  the same config files separately. When a score is wrong, find which check raised it before
  changing the one you expected.
- Cycle detection does not change the result, because git's own depth limit also stops a cycle.
  It changes the work done (each file read once instead of once per level), so it is tested by
  counting reads with `measure_reads`, not by the level.
- A shell commit is always 101, so it cannot show a hook raise. `git checkout -b` (20 when the
  include is followed, 85 when it cannot be) does.
- `gitdir:` uses git's wildmatch with `WM_PATHNAME`, where `*` stops at `/`. The existing
  `glob_match` lets `*` cross `/`, so a new matcher was needed. It refuses `[:class:]` rather
  than guess.
- A security review found that following includes trusted files the agent can write in the
  same command (`echo … > shared.gitconfig && git fetch`), and branch state the command can
  change (`git checkout -b x && …` before an `onbranch:` include). Following a config is only
  as safe as the files it names are fixed for that command. An include inside the run or
  project now fails closed, and `onbranch:` applies whatever the branch.
- Where a path resolves is not where it can be changed from. A path through a link in the run
  resolves outside, yet the link is in the run and the command can replace it. The writable
  check judges the path as written too, not only `infer_path_scope`'s resolved answer.
- Read git's source, not a description of it. Following "git matches before and after links"
  led to resolving links in the `gitdir:` pattern too, which git never does: `include_by_gitdir`
  resolves the git dir, then retries it as given. `config.c` also showed that a missing
  include is skipped at any depth (the depth check runs only after `access_or_die` finds the
  file), that `./` patterns compare the including folder literally, and that `gitdir/i:` folds
  ASCII only.
- A writable-include check has to compare locations, not spellings. A link in the home that
  points into the run, `lnk/..` (the kernel resolves `..` after the link), and a case swap on a
  case-insensitive disk all reach the run under a spelling that doesn't start with it.
- The config git reads depends on the repo the command runs in, not the run's: `cd vendor/lib
  && git fetch` and linked worktrees that share one `config` need their own answers, so the
  caches are keyed by git dir.
- "Unobservable" needs a search, not a few probes. Round 4 gave the command's repo three
  states; its unknown arms changed no level (a git command outside the run is already a write
  outside), so they were deleted. Round 4 also dropped the fallback to the run's repo and called
  that unobservable too. The re-review found a folder that is in the run's scope yet holds no
  repo (scratch, the sandbox's private `/tmp`) with `--git-dir` naming the run's repo: the
  remote check was skipped and a fetch to an outside `origin` fell from 101 to 90. Look for the
  folders where the rule you lean on (here `outside`) does not fire.
- Use the repo git uses, in git's order: `--git-dir`, then `GIT_DIR`, then the folder. A raise
  that only checks the folder misses a command that names its repo elsewhere. Where a check
  can only raise, a fallback to the run's repo covers what Tamma can't see (`GIT_DIR` from a
  sourced file); where the guard already gives the highest level (a push with no repo of its
  own), a fallback changes nothing and was left out.
- Two mechanisms that cover for each other hide each other from mutations: with the git dir
  ignored the fallback found the run's repo, and with the fallback removed the git dir did.
  Each needs a case only it can get right (a folder that is a repo of its own; a sourced
  `GIT_DIR`).
- A test asserting a lowering in a nested repo failed on both the old and the new code, which
  is how the same-repo guard came to light: run new tests on the fix too, not only the base.
- git's set loop compares each character before it reads a following `-`: `[c-a]` matches `c`.
- The repo git uses has more inputs than the git dir: `GIT_COMMON_DIR` moves `config`, a
  relative `--git-dir` is placed after every `-C`, and a variable an earlier part exported never
  reaches the git part's own environment. Each was a way to read the run's safe remotes while
  git reads another config. Cache keys must hold every input too: one keyed by git dir alone
  reused the first fetch's remotes for a second fetch with another common dir.
- Check the level a raise could reach before adding it. Every raw `git push` is already 101,
  so a push-side remote raise can't change anything; the fetch side is where it matters.
- git's `WM_CASEFOLD` is not "lowercase everything". Set letters and escaped letters keep
  their case, and a lowercase letter also matches a range that holds its uppercase form.
- An unknown `includeIf` condition fails closed, unlike git, which ignores it. A later git
  may apply the include, and an applied include can lower a score by shadowing a rewrite.
- Each input to "which repo" has to be read the way git reads it. Round 7 found three that
  weren't: a `--git-dir`/`GIT_DIR` naming a gitfile (git opens the repo it names; Tamma fell
  back to the run's), a `--work-tree` that moved the folder walk (git still looks from the
  `-C`/`cd` folder), and `NAME+=value`, which bash treats as setting `NAME` but the parser
  didn't take for an assignment. The normalizer already turned most appends into
  `$tamma_unread_value`; `export`/`declare` arguments reached the parser as written. An append
  there now reads as that same unread value. A probe found the npm check took any unread
  location for "not global", so `npm_config_location+=global npm i` fell from a global install
  (90) to 85; an unread location now counts as global. Check what value a downstream check
  actually receives before designing a representation for it: the first version of this fix
  (`${NAME}value`) never reached the npm check, because the normalizer had already replaced it.
- `includeIf "gitdir:"` matches the git dir as `--git-dir`/`GIT_DIR` wrote it, then resolved.
  The written path is part of the repo's identity for the caches, as the common dir is.
- Round 7 deleted the push-side raises (outside remote, and offline) as unobservable: every raw
  push is 101 as shipped. Round 8 put them back as one floor. An account may lower
  `git.push.shell` (it isn't locked), and then only the floor keeps an outside push at 101.
  "Unobservable" has to hold under every resolver, not only the shipped levels.
- Merging #934 (the inherited environment on the context) left one clash git did not show: the
  repo lookup still read `GIT_DIR`/`GIT_COMMON_DIR` from the line or this process. It now weighs
  what the agent's shell may hold; when that can't be told (nothing known, or two possible
  values) the repo is unknown and the remote check fails closed. The cached url rules are keyed by
  the repo and hold only for the same environment and folder. The hook check follows an include
  with each home the shell may have.

## Open
- #933: the hook check says "no hook" when the command's folder is unknown or has no repo.
- #935: `HOME=` on a git command moves its global config, but the checks read the real home
  (`XDG_CONFIG_HOME=` and `GIT_CONFIG_GLOBAL=` are covered here).
- #941: `GIT_DIR` or `GIT_COMMON_DIR` set by a sourced file, in a folder that is a repo of its
  own: Tamma reads that folder's repo, git reads the sourced one.
- `cd lnk && git fetch` through a link: git matches `includeIf "gitdir:"` against the folder as
  `$PWD` spells it too; the folder walk keeps only the resolved git dir.
- `env A+=b` and `sudo A+=b` set a variable named `A+` there, but Tamma reads them as an
  append to `A`. That can only raise a score (the value is unread), so it stays.
- Round 8 lessons:
  - A context with no folder (`cwd` unset) runs at the run root. A chain that ends at
    `ctx.cwd` falls through to whatever overrode it (here the work tree). End each folder
    chain at the run root, and test the no-`cd` form, not only `cd`/`-C`.
  - A gitfile named by `--git-dir`/`GIT_DIR` fails closed wherever git refuses it. A looser
    read follows files git refuses; a refused gitfile leaves the repo unknown, so the remote
    check fails closed. Its 4 KiB cap is a conservative one (git's is 1 MiB); over it fails
    closed. The folder walk stays loose: made strict, it would climb past a broken `.git` file
    into a repo git never uses.
  - A value Tamma can't read is unknown in every check that reads it: `npm_config_location=$X`
    may be `global`, as `npm_config_global=$X` may be on.
- Round 9 lessons:
  - A raise that only fires under an override is still a raise to test: run the push checks
    under a resolver that lowers `git.push.shell`, or the path-remote raise goes unobserved.
  - One question, one helper: the remote-name guard, the push loop and the fetch loop each
    verified a remote with their own copy, and the copies read different folders. They now
    share `is_verified_configured_git_remote_for`, reading from where git runs.
  - A floor that needs the disk must fail closed without it: no run folder now means the
    remotes are unknown, as offline does.
- Round 10 lessons:
  - When one helper replaces several copies, delete the old wrapper in the same change. Two
    callers kept the run-repo-only wrapper, so `--git-dir=<other repo> push origin tamma/x`
    still counted as the run's own branch.
  - "Verified" and "the run's own" are different questions. A remote of another repo can be
    a safe network URL and still not be the run's: an owned-branch push also needs the repo
    git uses to be the run's.
  - A missing run folder is "remotes unknown" for every network command, not only push. Tests
    that used a synthetic run folder for a low `git fetch` were leaning on a fail-open path.
- Round 11 lessons:
  - A floor applied before the rules takes the name at a tie. `consider` keeps the first
    classification at a level, and the push floor ran before `git.push.shell` was chosen, so a
    101 push on a synthetic run folder became `fs.write.outside`. Nine table tests went red
    (one inline, eight in the review tables). The push raises now run after the rules, so a
    push's own action keeps its name at the same level and an override still can't loosen it.
  - "The run's own" means the repo git uses is the run's, whatever moved git there: `-C` and
    `cd` into a nested checkout as well as `--git-dir`/`GIT_DIR`. Compare the repos every time
    the run folder exists, not only when a dir is named.
  - A helper that answers "verified" must fail closed with no disk to check. The synthetic
    `/workspace` fallback in `is_verified_configured_git_remote_for` was a fail-open path;
    tests that need a low fetch or push use a real repo.
  - Run the full crate suite, not only the filtered binaries, before a push that changes a
    shared default: the filtered set missed eight of the nine table tests.
  - A check no mutation can catch is code to delete: the run-folder `exists` filter in
    `is_run_repo_push_remote` repeated what `git_repo_for_command` already returns.
- Round 12 lessons:
  - A named git dir that can't be placed must not fall back. `--git-dir` outside the project
    and `GIT_DIR=$X` left `git_dir` empty, so the repo was found from the folder, and the run's
    own repo vouched for a push to another. `CommandGitDirs::unusable` now covers every named
    git dir or common dir Tamma can't place or open, and the remote checks fail closed on it.
  - Before calling a pin "no change", run it on main: a reviewer reading main's code can
    reasonably expect the opposite. Paste the result.
  - Two worktrees sharing one cargo target folder share the crate's build: after a build in
    the other tree, cargo calls this tree's unchanged files fresh and runs the other tree's
    code. Touch the sources before every run after switching trees, and check "Compiling".
  - Test a fact at the level that shows it. No shell push shows `branch.owned_by_run` in its
    classification (`git.push` matches only Tamma's own push; a raw push is 101, or the 85
    fallback when lowered), so ownership is tested on `infer_bash_facts` and S1 directly.
- Round 13 lessons:
  - Pin the allowed side next to the refused one: the run's own git dir, named relative or
    absolute, and its own common dir still count as the run's. A fail-closed fix that also
    refused those would pass every refusal test.
  - Every path reader fails the same way when the path budget runs out. `check_chdir` read an
    empty resolution as outside; `check_dir_outside` read it as inside, at a placeholder path.
- Round 14 lessons (the first full CI run: four red tests, all fixtures):
  - Build test folders in Tamma's spelling (`tamma_core::paths::canonicalize`). A Windows
    runner's temp folder is `RUNNER~1`, and `literal_cd_target` reads a `cd` to any folder with
    a `~` in it as unknown, so every fetch after it was 101: two controls failed, and the 101
    assertions next to them passed for the wrong reason. `std::fs::canonicalize` gives `\\?\`
    paths there, which no result of Tamma's has.
  - On Linux the temp folder is `/tmp`, which a private `/tmp` puts in the run's scope: a
    test's "outside" folder under it isn't outside. Pick one that can't be.
- #946: `insteadOf` rewrites of literal URL operands; the outside floor for a repo config that
  failed closed; a strict `.git` file reader for the folder walk (git dies there, it doesn't
  climb); `.git` symlink folders; `is_git_directory` for a named gitfile's target.
- Includes set through `GIT_CONFIG_COUNT`/`GIT_CONFIG_PARAMETERS` still fail closed.
- `hasconfig:remote.*.url:` fails closed; following it needs every config's remotes first.
- #923 merges this in and raises the fail-closed score to 101.
