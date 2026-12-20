---
schema: 1
kind: pr
pr: 922
title: Visual verify leaves git-ignored files out of "checkout differs" and checks head scripts before consent
date: 2026-12-20
session: 7062c29f-c974-461f-9500-a617d67344dc
agent: claude-code
---

## What happened
This is the follow-up to #874, which was squash-merged as 31d0d79a9. The branch's own commit,
baf3abb72, was never pushed. It merged with main after main had changed `visual_verify.rs` in
#880, #903, #907, #909, #910, #911, #914 and #919, leaving 9 conflicting hunks in
`visual_verify.rs` and 1 in `tests/chat_model_pin.rs`.

- `checkout_differs_from_inspect` now uses script bodies plus a fingerprint limited to files
  `git ls-files` lists in either checkout. The fingerprint is computed through main's
  `preview_commands_fingerprint_checked_inner` and `RepoManifestCache`. A `CapExceeded` on
  either side counts as "different".
- A git-ignored `.npmrc` or `.yarnrc.yml` is followed to the files it names only when the
  config itself is tracked.
- Before consent, the committed `head` is checked for a preview script with
  `git show head:package.json`.

Review round 2 (a Sonnet review, no blockers) changed it:
- **Only ignored files are left out.** Round 1 compared tracked files only, so a new
  uncommitted `.npmrc` that no ignore rule covered stopped counting as a difference. Main
  had counted it. The file set is now `ls-files --stage` plus
  `ls-files --others --exclude-standard`.
- **Submodules and nested repositories count in full.** A gitlink and an untracked nested
  repository (`dir/`) keep every path inside them, so a changed or uninitialised one still
  counts as a difference.
- **The decision is a pure function.** `decide_checkout_divergence` takes the file-listing
  closure and the fingerprints. A failed listing compares every file, a cap on either side
  counts as different, and `gate_revision` binds the working copy's fingerprint, so each
  divergence gets its own approval.
- **`head_has_preview_candidate_scripts` returns `Err`** when git cannot read `head` or
  `package.json` is over `MAX_FINGERPRINT_FILE_BYTES` (a bounded `cat-file`). The caller
  then keeps its candidates, and the worktree step reports the failure as before. A
  symlinked `package.json` is left to the full detection.

Round 3 fixed a Windows-only bug. In run 50589051771, Windows CI asked for approval at dial
100 when nothing had changed. With `core.autocrlf=true` (the runners' default), the `head`
worktree gets CRLF `bun.lock` / `yarn.lock`, while the working copy keeps the LF bytes the
test wrote, and the comparison hashed raw bytes. The first fix hashed files with
`git hash-object --stdin-paths`. A security review of that commit (89fd84fce, never merged)
found three problems:
- It ran the checkout's own filter drivers (`filter.<x>.clean` from `.git/config`) before
  any approval.
- It let `.gitattributes` decide whether two files compare equal.
- It mis-paired `"`-prefixed paths, which `--stdin-paths` C-unquotes.

Round 4 replaced it. The comparison fingerprint reads CRLF as LF in Rust (`crlf_to_lf`) and
runs no git for hashing. The trade-off: a change of line endings alone no longer makes dial
100 ask. The approval fingerprint still binds the exact bytes that run. The comparison's two
remaining git calls (the unignored-file listing and the head `package.json` check) go
through `repo_guard::for_checks`: `SAFE_OPTIONS` (no replace objects, no fsmonitor), filter
drivers off, grafts refused.

Round 5 (security re-check of round 4) closed a lazy fetch. In a partial clone the head
`package.json` blob may be missing, and `git cat-file` would fetch it through the
checkout's own `core.sshCommand` before approval. `repo_guard::for_checks` now covers every
caller: it refuses a partial clone (`extensions.partialClone`, or any promisor remote), sets
`GIT_NO_LAZY_FETCH=1`, and without `network` sets every transport to `never` and
`core.sshCommand=false`. The CRLF reading was narrowed to package-manager data files
(`package.json`, the text lockfiles, `.npmrc`, yarnrc) that git would call text (no NUL, no
lone CR). Executed and binary files keep their exact bytes: scripts (`bin/*.sh`,
`.pnp.cjs`, pnpmfiles), `.env*` files and `bun.lockb`. A refused listing is now logged at
`warn!`, showing only `for_checks`'s own path-free reasons.

What changes for people (shepherd ruling: refusing partial clones is accepted, fail closed).
In a partial clone (`git clone --filter=...`, or any promisor remote) Tamma cannot compare
the committed checkout with the working copy without risking a fetch, so the checkouts
always count as different: dial 100 asks before running the preview, and the approval
starts with "This checkout is a partial clone, so Tamma cannot safely compare the committed
checkout with your working copy and asks before running it." A safe partial-clone path is
tracked in #938.

The Linux CI run at 600453284 failed in
`devruns::trusted::a_missing_object_is_never_fetched_even_past_the_settings_check`: its
fixture is a real partial clone, which `for_checks` now refuses. The refusal is right. The
test now asserts it and proves the deeper layer (`GuardedRead` sets `GIT_NO_LAZY_FETCH`
itself) on the checkout's unguarded git.

Round 6 (review of round 5):
- **B1:** a bare `promisor` key (no `=`) is true to git, but the parser read it as false,
  so a real lazy fetch could happen. Records with no value now read as true.
- **S1:** a checkout's own `protocol.<name>.allow=always` (`ftp`, a `foo::` remote helper)
  beat `-c protocol.allow=never`. Checks without `network` now set `GIT_ALLOW_PROTOCOL`
  empty, which beats every setting.
- **S2:** `GIT_NO_LAZY_FETCH` came in git 2.45.0 (`Documentation/RelNotes/2.45.0.txt`) and
  in the 2.39.4, 2.40.2, 2.41.1, 2.42.2, 2.43.4 and 2.44.1 security releases. Older git is
  not refused (Ubuntu 22.04 ships 2.34): with complete partial-clone detection (see round 7)
  a non-partial checkout never lazy-fetches. Round 7 replaced the version-string gate with a
  probe (`git --no-lazy-fetch version` exits 0 from 2.45.0 on; the security releases above
  have the variable but not the option). A git that refuses the option is recorded once per
  git program as `REPO_GUARD.LAZY_FETCH_GUARD_UNCONFIRMED` (a `tracing` event; tamma-git has
  no workflow event sink): Tamma cannot confirm that it honours the variable. On it the
  deeper-layer test prints SKIPPED for the guarded read; the refusal and the control still
  run.
- **S3:** `GuardedRead::new` had its own stricter promisor check. `for_checks` is now the
  one detector. A non-partial checkout missing an object is tested through the real
  `NaRepo::new` path, and the partial-clone test has a control: plain git does fetch.
- **Nits:** a stale doc fixed; `ls-files --stage` lines without a tab fail closed instead of
  panicking; the "settings could not be read" arms are tested with a git that exits 2;
  `partial_clone_asks_and_says_why` also runs with a bare key.

Round 7 (re-check of round 6):
- **Blocker:** `remote.<name>.partialCloneFilter` alone makes a promisor remote, whatever
  its value (empty, `no`, `0` are filters) and even beside `promisor = false`. The detector
  read only `promisor`, so such a checkout passed and could lazy-fetch on an older git. The
  regex now also matches `partialclonefilter`, and any such record is a partial clone from
  the key alone. Real-git tests through `for_checks` cover it alone, empty, beside
  `promisor=false`, and a promisor key in an `include.path` file and in `config.worktree`,
  each with and without `network`; they were pushed failing first.
- The offline `-c protocol.*=never` / `core.sshCommand=false` list was redundant with the
  empty `GIT_ALLOW_PROTOCOL` (the floor) and is gone; the test reads that the variable is
  set and empty offline.

Re-review of round 7 (no blockers): the probe's answer was recorded by the first call,
whatever it was and whichever git it asked. It is now kept per git program, and only for a git
that answered. The probe is also asserted on a real git, and the fake gits check argument order.

## What we learned
- Git reads a bare boolean key (`promisor` with no `=`) as true, and
  `config -z --get-regexp` prints it with no newline. A parser that treats a missing value
  as empty reads it as false.
- `-c protocol.allow=never` does not beat a repository's own per-protocol `allow=always`.
  Only `GIT_ALLOW_PROTOCOL` beats every setting.
- Check a version claim against the project's own release notes: the variable this guard
  relies on arrived one release later than remembered.
- Two parts of baf3abb72 had no effect on main, and mutation testing showed it:
  - The static-fallback resets of the fallback and skip reasons and the flow flags. The
    reasons are always `None` while a worktree exists, and `fell_back_to_static` (#874)
    already enables the static flow. A temporary `panic!` confirmed that the test reaches
    the branch, so the resets were removed.
  - The per-file `is_tracked` checks in `register_pm_dir`. The final file loop already drops
    untracked files.
- The cheap head check classifies scripts without a root. Monorepo forms such as
  `pnpm --filter web dev`, `turbo run dev` and `npm-run-all dev:*` still count as candidates
  there, so the check never drops candidates that main's root-aware detection would keep.
- A git-ignored config that names a tracked file is the case that tells the gate apart from
  the per-file filter: the committed checkout has no config, so only one side follows the
  reference.

- "Tracked" was the wrong set: the false positives came from *ignored* files, and an
  untracked file that no ignore rule covers is a real difference. Name the set after the
  case it targets.
- A failed `git ls-files` cannot reach the "checkout differs" comparison through the real
  flow: the manifest listing runs the same command earlier and skips the auto-detected
  preview first (pinned by `unlistable_working_copy_never_runs_the_preview`). The `None`
  path is therefore tested on the pure decision function.
- The approval rebinding (`:diff:<working-copy fingerprint>`) had no test until round 2.
  Two divergences of the same workflow now have to give two bookmarks, while a change to
  an ignored file keeps the same one.

- `package.json` was never affected because it is hashed by its parsed JSON. The bug
  appeared only once a lockfile entered the comparison, and only on Windows.
- `git worktree add` shares the repository's config, so `core.autocrlf` set in a test repo
  applies to the preview worktree on macOS and Linux too. That makes it a cheap way to
  reproduce Windows checkout behaviour locally.
- Comparing checkouts by raw bytes breaks on line-ending conversion. Asking git to normalize
  is worse: git's filters and attributes are settings the checkout controls, so they can
  start programs and decide the result. Normalize CRLF in Rust instead.
- `git status` (unlike `ls-files`) runs clean filters. Every git command run on an agent's
  checkout before approval needs `repo_guard::for_checks`.
- Reading an object can run a program too: in a partial clone a missing blob is fetched on
  demand, through the transport the checkout's own settings name. Guarding settings that
  start programs has to include the ones that only run on a fetch.
- Normalizing line endings is safe only for data that is parsed. In a shell script `\` then
  CRLF is not a line continuation, so CRLF and LF there run differently.

## Keep doing
- Mutate each part of a carried-over change after merging it with main: code that main made
  redundant only shows up as a mutation that survives.

- Reproduce a CI-only failure with a test that fails on every OS (here, `core.autocrlf`
  in the test repo) before changing code.

## Open
- Main's preview worktree setup runs `git status` without `repo_guard`
  (`tamma_git::deps::worktree_has_manifest_or_lockfile_diff`), so a checkout's own
  `filter.<x>.clean` runs before the preview-command approval. The probe in #922 saw it run.
  Main's manifest scan (`git ls-files` in `RepoManifestCache`) also runs without
  `SAFE_OPTIONS`. Both need their own PR (#936, #937).
- `VisualPreviewWorktree::create` runs `git worktree add` with plain git, so a partial
  clone could fetch through its own transport settings. The git-guard PR (#936, #937)
  fixes it.
- Fingerprint gaps that predate #922: a file over 4 MiB is hashed by its length only, and
  an unreadable file hashes the same on both sides. Both need their own PR.
- `process_parsed_segment` still follows `.npmrc` references from nested PM config files
  without the tracked gate. A git-ignored nested `.npmrc` that names a tracked file can
  still cause a false "checkout differs" prompt. This fails safe: the result is an extra
  prompt, not a missed one.
