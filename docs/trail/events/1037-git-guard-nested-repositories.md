---
schema: 1
kind: pr
pr: 1037
title: Preview worktree setup and manifest listing run guarded git; the checkout runs only the person's programs
date: 2026-12-20
session: 7062c29f-c974-461f-9500-a617d67344dc
agent: claude-code
---

## What happened
#922's security probe found that visual verify runs a repository's own programs before the person approves the preview:
- **#936:** `deps::worktree_has_manifest_or_lockfile_diff` ran `git status` with plain git, so a `filter.<x>.clean` from `.git/config` ran.
- **#937:** the preview manifest listing (`RepoManifestCache`) ran `git ls-files` without `SAFE_OPTIONS`.

Both now run through `repo_guard::for_checks`, with filters off. It carries #922's round-5 hardening: partial clones refused, `GIT_NO_LAZY_FETCH`, and with no network an empty `GIT_ALLOW_PROTOCOL`.

The shepherd then ruled that the preview checkout itself (`git worktree add` in `VisualPreviewWorktree::create`) must be guarded too. Before, it could lazy-fetch in a partial clone and ran the repository's smudge filters and `post-checkout` hook. Turning every filter off would break Git LFS previews, so `repo_guard::for_checkout` trusts settings by scope:

- **Trusted (the person's):** `system` and `global` settings, and Tamma's own `-c`.
- **Not trusted (the repository's, which an agent can write):** `local`, `worktree`, and every file they include (`--show-scope --includes`).

Every setting naming a program that the repository sets is taken back:
- **How:** set to the person's value for the same key, or emptied when they have none.
- **Single-valued settings:**
  - `filter.<x>.{clean,smudge,process,required}`;
  - `core.sshCommand`, `core.askPass`;
  - the settings `git-lfs` reads to start programs: `lfs.customtransfer.<x>.{path,args}`, `lfs.standalonetransferagent`, `lfs.extension.<x>.{clean,smudge}`.
- **Lists:** `credential.helper` and `credential.<url>.helper` are reset with an empty value, then given the person's own helpers again, in their order.
- **Refused:** a repository that sets `hook.*` or `includeIf.*` (conditional includes can stay dormant in the main checkout and activate inside the linked worktree).
- **Also set for the checkout:**
  - graft/replace checks (`dirs` + `check_grafts`, matching `for_checks`);
  - hooks only from an empty folder Tamma owns (`core.hooksPath`);
  - `submodule.recurse=false`;
  - git's transports refused;
  - `GIT_NO_LAZY_FETCH=1`;
  - partial clones refused;
  - `SAFE_OPTIONS` (no fsmonitor).
- **Not taken back:** `lfs.url`, `remote.*.lfsurl` and the `lfs.<url>.access` settings name endpoints, not programs. A committed `.lfsconfig` can set them too, and no `-c` reaches that file.

The `git-lfs` finding is filed as #939 and fixed here. Partial clones are refused fail-closed (shepherd ruling); a safe path is tracked in #938. In a partial clone the auto-detected preview is not started, and the outcome says why in plain words.

A repository nested in the checkout (`git init n && git add n`) was a second way in: a plain `diff`, `status` or `add` runs `git status` inside it, and so its own `filter.<x>.clean`. The runner now adds `--ignore-submodules=dirty` to every read; `nested::stage` keeps tracked nested repositories out of `git add` and stages their commit ids; `nested::changed` looks inside with their programs switched off where an edit there must count (including `project_checks` private review indexes via `nested::has_changes_in_index`). A real merge over uncommitted tracked edits is refused (`nested::check_merge`) when a nested repository's own settings start programs or configure a partial clone, and the project check's status read stops at the run's deadline. A merge-back whose commit fails, errors, or cannot be taken back puts the saved index file back and removes `index.lock` even if the rename fails.

## What we learned
- `-c diff.ignoreSubmodules` does not protect: the checkout's `.gitmodules` and `submodule.<n>.ignore` beat it. Only the command-line option does.
- Replacing `git add` wholesale with `diff-files` + `update-index` matched on the obvious cases and differed on sparse checkouts, a folder replaced by a symlink and a folder renamed only in case. Keep `git add` and exclude only what it must not touch; compare against it over a table of cases.
- Git hands command-line settings (`-c`, `--config-env`) to the programs it starts, through `GIT_CONFIG_PARAMETERS`. So an override reaches `git-lfs` as well as git. The end-to-end test runs a real `git-lfs` smudge of a missing object on CI runners that have `git-lfs`.
- A program the person trusts (their LFS filter) can still run a program the repository named, through settings that program reads. Guarding git's own settings is not enough; guard what the trusted program reads too.
- In a git config file, `;` starts a comment: a test value with `;` must be quoted.
- `git worktree add` (git 2.54) checks out no submodule even with `submodule.recurse=true`. The override stays, and the test reads it back, because a later git might recurse.
- Turning lazy fetching off alone was not enough to keep a test's intent: a fixture that is a real partial clone is now refused earlier, and the deeper layer is proven on the checkout's unguarded git (the #922 Linux failure).
- A run's stored output is not local: the completion check copies its message into an event, and `workflow.status` puts it in the Orchestrator's prompt and in MCP replies. A detail only the person should see needs its own Desktop-only read (`orc.start_proposal`, `workflow.nested_changes`).
- `git merge` (non-fast-forward, over uncommitted tracked edits) runs `git stash create` to save its state whatever `--no-autostash` or `merge.autostash` say, and that stash enters nested repositories. Check what a command runs with `GIT_TRACE`, not from its options.
- `git add` can exit 1 and still leave files staged (`add.ignoreErrors`). Put back the saved index file, not `HEAD`: an agent's staged version can be the only copy.
- Tests setting `GIT_CONFIG_GLOBAL` must also set `GIT_CONFIG_NOSYSTEM=1` so runner `/etc/gitconfig` (such as Ubuntu's `filter.lfs.process`) does not shadow the test's global config.
- `Permissions::set_readonly(false)` triggers `clippy::permissions_set_readonly_false` even inside a `#[cfg(windows)]` block, which only compiles on Windows CI; annotate Windows-only readonly clears explicitly.

## Keep doing
- Prove a guard with a control run: every end-to-end test here also runs the unguarded command and asserts that the marker does appear.

## Open
- None from this PR. #938 tracks allowing partial clones again.
