# Workflow execution trace

## Before

- CLI dispatch in crates/tamma-cli/src/ops.rs:92–114 sent repo_path and dry_run. It exposed no test or lint argv.
- crates/tamma-workflows/src/engine.rs:500 stored the path. Stage context at line 951 dropped it, as did the hub agent request at crates/tamma-workflows/src/ports.rs:215.
- Both turn entry points reached crates/tamma-providers/src/hub.rs:2353, which built a context with cwd unset at line 1417. Claude selected its account profile at drivers/claude.rs:225.
- crates/tammad/src/daemon.rs:443–451 installed document and chat ports. The implementation and forge defaults in crates/tamma-workflows/src/service.rs:75 remained in place.
- crates/tamma-workflows/src/engine.rs:1077 required a test argv, line 1154 invoked the implementer, and line 1405 invoked the forge. Line 813 let dry runs execute document stages. Cancellation at line 684 only updated durable state.

## After

- `crates/tamma-cli/src/ops.rs:92` sends the explicit repository and verification argv. For an interactive ADL run, it shows discovered commands for confirmation. Scripts can pass `--test-command cargo test --lint-command cargo clippy` or persist the argv with `tamma config set project.test_command '["cargo","test"]' --repo .`. Discoveries are available from `config.resolve` with `section: "project"` (`crates/tamma-threads/src/config/commands.rs:7`).
- The test command stage (`crates/tamma-workflows/src/test_command.rs`). A project's test command is only ever the person's answer to its card, kept in Tamma's runtime config (`project.test_command`, with a digest of the files that define what it runs). A repository's `.tamma/local.toml`, a `workflow.start` or Orchestrator `test_command`, `tamma run --test-command` and a benchmark kit never confirm one. At most, they are offered on the card as suggestions.
  - When a run that needs the command reaches the stage (a local ADL run before Implement, a `tamma-ai.*` playbook before it starts, a standalone Tamma AI run before it is sent) and there is no confirmed command, or what it runs has changed since it was confirmed, the person is asked once per project.
  - Suggestions come from manifest and file names only (`test_candidates` in `crates/tamma-threads/src/config/commands.rs`); nothing is run to find them.
  - Only the local person (`local-uid:`) answers the card. Agents, Tamma, schedules, paired computers and Lawh never do. A confirm always sends the command; a decline is stored too.
  - Nobody to answer (`tamma ai run start --no-person`, `tamma run --no-person`, or an agent's run) ends not done with exit 8.
  - The command's program comes from a sanitized system path, never from the project, a worktree, Tamma's data folder or a folder anyone can write to.
  - A standalone Tamma AI run has no worktree of its own: its check runs in the project folder it worked in.
  - Events carry ids, kinds and counts only.
- `crates/tamma-workflows/src/engine.rs:535` resolves missing commands from the project catalog, and line 1011 selects the stage's managed checkout or the selected repo. `crates/tamma-workflows/src/orc.rs:529` resolves the project folder from its root thread or its previous workflow.
- `crates/tamma-providers/src/hub.rs:313` exposes `TurnSpec.cwd: Option<PathBuf>` to trusted in-process callers. Supply the canonical authorized project root or managed worktree path. Both streaming and synchronous dispatch validate it at line 2296 and set driver context and prompt. The field is excluded from IPC deserialization.
- `crates/tammad/src/daemon.rs:485` binds the implementer. `crates/tamma-workflows/src/ports.rs:470` routes each editing phase through the live provider registry. `crates/tamma-workflows/src/engine.rs:1135` executes verification in the worktree and seals the checkpoint.
- `crates/tammad/src/workflow_forge.rs:25` advances the managed branch to the reviewed checkpoint and fast-forwards the checked-out, pinned base. With a GitHub origin and a project forge account, `crates/tamma-connectors/src/service/git_push.rs:34` sends the reviewed commit using authenticated HTTPS, and the normal forge PR adapter opens the PR. Local-only workflow outputs record why push and PR were skipped.
- `crates/tamma-workflows/src/engine.rs:891` computes the entire dry-run structure before dispatch. Line 737 cancels the drive's provider control, which covers current and subsequently registered turns until the driver releases its claim.

Chat proposals retain the desktop confirmation format. After approval the engine pins the displayed lint argv as a workflow command, with explicit commands taking precedence over project settings. The chat integration test executes both approved commands in the managed checkout.

## Shared daemon test fixture

Unix integration tests can include `crates/tammad/tests/common/fake_provider.rs` and call `register(client, fixture_dir, rules)`. It installs a Python 3 executable speaking Claude stream-json, registers isolated author and reviewer accounts and routes project `example` to `fixture-model`. Each rule matches a prompt substring and writes its `files` relative to the process cwd. Set `approval: true` to wait for a permission response or include `hang: true` to exercise forced termination. Document turns use the canonical workflow fixtures. The executable returns model usage and records cwd, PID and prompt in the private temporary fixture directory. The end-to-end example is `project_workflow_edits_tests_commits_and_merges` in `crates/tammad/tests/workflows.rs:735`.
