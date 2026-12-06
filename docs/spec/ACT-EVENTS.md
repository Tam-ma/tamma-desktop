# Act events (`ACT.*`)

The event contract for what agents and Tamma *do*. Source of truth in code:
`crates/tamma-core/src/act_events.rs` (types, fields, bounds, content check). This page and that
module change together. Coverage per action id is in [ACT-EVENTS-COVERAGE.md](ACT-EVENTS-COVERAGE.md);
every place in the code that spawns, writes or calls out is in [ACT-SITES.md](ACT-SITES.md).

## The rule

**Act only, never content.** An act event names the act: the action id, the program, the path, the
commit sha, the branch. It never carries command output, file contents, diffs, request or response
bodies, prompts, search queries or patterns, query strings, environment values, tokens, commit
messages, or reflog author names and emails. Sizes (`inputBytes`, `outputBytes`) stand in for
content. Free text is content too: a name a harness reports (a tool's title, a server, an agent
type) is kept only when it is an identifier (letters, digits and `_ . : / + -`, at most 120
characters), and is `null` otherwise.

**Checked when written.** `act_emit` passes every event through `act_events::sanitize` before it
is stored. Each type has a field allowlist (`allowed_fields`). A field outside it, a field with a
content key (`content`, `output`, `diff`, …) at any depth, or a field with a string longer than
300 characters is removed, and `dropped` lists the names removed. A correct recorder never sets
`dropped`; the contract test asserts that it is absent.

**No hosts.** No stored event names a network host (the rule the net-scan tests enforce for every
stored event, act events included). A command line is recorded only as its shape (see `command`
below), so no host, path or value from it is stored. A web fetch records only its `scheme` and
`hostClass`.

**Permanent.** Act events live in store A, Tamma's event store (`dcb_events` / `dcb_event_tags`),
which is never deleted, pruned, compacted or expired (see
[EVENT-SOURCING-AND-WORKFLOWS.md](../architecture/EVENT-SOURCING-AND-WORKFLOWS.md#the-event-store-is-never-deleted)).
That is why they are act-only and bounded: they must stay small enough to keep forever. Full
payloads, for agent recovery, belong to the separate context store (store B, #525), which joins to
these events by `workflowId`, `threadId`, `turnId` and `toolCallId`.

## Who emits them

The shared live-turn registry (`crates/tamma-providers/src/turns/act_log.rs`) emits them for every
turn of every provider: Claude, Codex, OpenCode, Pi, Cursor, Gemini, Antigravity and the other ACP
harnesses, the HTTP API drivers, and Tamma's own Orchestrator chat. Every driver turns its stream
into the same `ToolCallStarted` / `ToolCallCompleted` events, and the registry records each one,
so no tool, by any name, is left out.

Repo-derived events (`ACT.FILES.CHANGED`, `ACT.GIT.*`) come from reading the checkout itself
(`crates/tamma-git/src/observe.rs`). The checkout's own git settings are the agent's, so they are
untrusted:

- Its git folders must be its own. `.git` is a real folder, or a linked worktree's `.git` file
  whose registration (`worktrees/<name>/gitdir`) points back at it. A `.git` file that points at
  another repository, or a link anywhere on the path to the git folders, is refused, and nothing
  is read. Every git command is then pinned to those folders (`--git-dir`, `--work-tree`).
- Every read uses the guarded git defaults (`repo_guard::for_checks`: every filter driver off, no
  file-system monitor, no replace refs, no maintenance) plus no signature program, and
  `git status` skips submodules.
- Git metadata files (`FETCH_HEAD`, reflogs, worktree registrations) are read with a size bound
  and never through a link. Their text is never recorded, and commit messages are never read.
- Every git command has a 20-second timeout, after which it is killed with its process group.
  `git status` output is capped at 8 MiB and `git for-each-ref` at 4 MiB. Only the new part of a
  reflog is read, at most its last 1 MiB. A read that is cut or fails records the marker below,
  never a silent nothing.
- A turn reads its checkout after at most 400 tool calls. Later calls record `observed: false`,
  and `ACT.SESSION.ENDED` counts them in `observationsSkipped`. The turn's end still reads once.

After each tool call that may change something (every tool
but the read-only ones: `Read`, `Grep`, `Glob`, `LS`, web fetch and search, todo lists), Tamma
runs one `git status`, one `git for-each-ref`, and reads the reflog, `FETCH_HEAD` and the worktree
list. It compares that with the previous read and records the difference against that tool call.
The turn's end reads once more (`toolCallId: null`), so a turn that is cut off still records what
it changed. Changes made by shell commands (`sed`, `git commit`, a build) are caught the same way
as `Edit`.

## Fields every act event carries

| field | meaning |
|---|---|
| `actionId` | The action id (`action-matrix-v2.toml`). For a tool call, the one Tamma's gate uses: `ReadPolicy::classify_decision`, through `decision_meta`, the same function the approval uses. A tool the gate doesn't know is `tool:unknown`, as the gate records it. For repo-derived events, the act's own id (`git.commit`, `git.push`, `fs.write`, …); `toolActionId` keeps the tool call's. |
| `level` | The action's effective autonomy level (101 = always ask). |
| `decision` | `auto` (ran without asking a person), `asked` (a person allowed it), `denied` (refused by Tamma, a person, or a timeout). `pending` appears only on `ACT.TOOL.STARTED` when the harness reports the call before asking Tamma; `ACT.TOOL.COMPLETED` always carries the final answer. |
| `decidedBy` | `tamma` (Tamma's gate decided) or `harness` (the provider ran it without asking Tamma: its own allowed tools). |
| `workflowId` | The run (also a tag). |
| `threadId` | The thread (also a tag): the delegated thread's id for a thread turn, the workflow's sub-thread for a stage turn, else the workflow id (Orchestrator chat: its route). |
| `turnId` | The live turn (also a tag). |
| `toolCallId` | The harness's tool call id. `STARTED` and `COMPLETED` pair up by it, and repo-derived events name the call they followed. `null` for turn-level facts and for what the turn's end read. |
| `role` | The agent's role, when the turn has one. |
| `dropped` | Only when the write-time check removed something: the names of the fields it removed. |

Tags: `workflowId`, `threadId`, `turnId`, and `projectId` when known. A thread's own acts are one
tag query (`threadId = …`, type prefix `ACT.`). Older events aren't retagged.

## Types

### `ACT.TOOL.STARTED` / `ACT.TOOL.COMPLETED`

One pair per tool call.

Both carry `toolName`: the harness's tool name when it is an identifier, else `null` (ACP
harnesses name a call by a free-text title, which is content). `STARTED` carries `inputBytes` and
the act. Fields are read only from the input fields named here, never from the whole input:

| `kind` | fields |
|---|---|
| `shell` | `program` (the first program run, after env assignments and `sudo`/`env`; `null` when it isn't a plain name), `command` (the command line's shape, at most 300 characters). A call whose input has no command field records neither. `cwd` |
| `file_write` / `file_read` | `paths` from the input's path fields (`file_path`, `path`, `notebook_path`, a patch's changed paths, ACP `locations`; never a search pattern, `target` or `destination`), relative to the checkout (outside it home folders become `~` and other absolute paths are redacted), at most 50, `more` |
| `search` | none (patterns are content) |
| `web_fetch` | `scheme`, `hostClass` (`loopback`, `lan`, `metadata`, `rebind`, `public`, `unknown`: the gate's own `classify_host`). No host, path, query or fragment. A URL that doesn't parse records neither. |
| `web_search` | none (the query is content) |
| `mcp` | `server`, `tool` (Claude `mcp__server__tool`, Codex `mcp:server/tool`) |
| `tamma` | `server: "tamma"`, `tool`, `targetThreadId` when the tool names another thread (reading another thread's history is recorded this way) |
| `agent` | `agentType` (a sub-agent / Task spawn) |
| `todo` | `items` |
| `other` | none |

**The command's shape.** A command line keeps its structure and loses every value. Kept: each
program name; the subcommand of a known tool (`git commit`, `cargo test`, `npm install`);
operators (`|`, `&&`, `;`, redirections such as `2>`); option names (`--force`, `-am`); and env
variable names. Every other word, an option's value, an env value, a quoted string, and a
heredoc's body become `<arg>`. An option that takes a value in the same word (`--password=x`,
`-px`, `-uroot`) keeps only its name (`--password=<arg>`, `-p<arg>`). So
curl with a user and password after `-u` and a URL with a query is `curl -u <arg> <arg>`, `python -c "…"` is
`python -c <arg>`, and `git commit -m "…"` is `git commit -m <arg>`.

`COMPLETED` carries `status` (`ok`, `error`, `denied`, or `cut_off` when the turn ended first),
`durationMs`, `outputBytes`, `exitCode` (when the harness reports one: Codex `exitCode`, Claude's
`Exit code N` on a failed command; otherwise `null`), `sandboxed` (Tamma's verified OS sandbox
confined the turn and the call didn't ask to leave it), and `observed` (`true` when the checkout
was read after the call, `false` when the turn's read budget was spent, `null` for a read-only
tool or a call cut off at the turn's end).

A completion whose start Tamma never saw is still recorded as `COMPLETED`, with `toolName: null`,
`durationMs: null`, and the gate's decision for that call if there was one (else `tool:unknown`
at level 101). Tamma keeps at most 256 open calls and 256 gate answers per turn, dropping the
oldest; a completion past that is recorded the same way.

### `ACT.FILES.CHANGED`

At most one per tool call. `files`: `[{path, kind, from?}]`, where `kind` is `created`,
`modified`, `deleted`, `renamed` (with `from`) or `restored` (back to its committed state). At
most 50 entries; `count` is the total and `more` how many were left out. `truncated` means
`git status` output was larger than 8 MiB. When the checkout can't be read after a call (a
refused or changed git folder, a timeout, a failed command), the event is still recorded with
`files: []`, `count: null`, `more: 0` and `truncated: true`. `actionId` is `fs.write`, or `fs.delete` when every
change is a deletion. Files committed in the same tool call are named by the commit instead.

### `ACT.GIT.*`

| type | fields | action id |
|---|---|---|
| `ACT.GIT.COMMITTED` | `sha`, `parents`, `branch`, `via` (`commit`, `amend`, `merge`, `cherry-pick`, `revert`, `rebase`, `pull`). One event per new commit, oldest first, at most 50 per moved branch; when more were made, the first listed carries `truncated: true`. No message. | `git.commit`, `git.commit.amend`, `git.merge.local`, `git.cherry_pick`, `git.rebase`, `git.pull` |
| `ACT.GIT.BRANCH_CREATED` | `branch`, `sha` | `git.branch.create` |
| `ACT.GIT.BRANCH_DELETED` | `branch`, `sha` | `git.branch.delete.local` |
| `ACT.GIT.BRANCH_SWITCHED` | `from`, `to` (`null` = detached), `sha` | the tool call's (no action id names a switch) |
| `ACT.GIT.MERGED` | `branch`, `from`, `sha`, `fastForward` | `git.merge.local` |
| `ACT.GIT.REBASED` | `branch`, `from`, `sha` | `git.rebase` |
| `ACT.GIT.RESET` | `branch`, `from`, `sha` (a branch moved to a commit that doesn't descend from where it was, or a reflog `reset`) | the tool call's |
| `ACT.GIT.TAGGED` | `tag`, `sha`, `deleted` | `git.tag.local` |
| `ACT.GIT.STASHED` | `op` (`push`, or `drop`: a pop is a drop plus the files it brings back), `count` (`null` when the stash reflog couldn't be read) | `git.stash` |
| `ACT.GIT.FETCHED` | `refs`: `[{remote, branch, from, sha}]` (remote by name, never by URL) | `git.fetch` |
| `ACT.GIT.PULLED` | `branch`, `from`, `sha` | `git.pull` |
| `ACT.GIT.PUSHED` | `remote`, `branch`, `sha`, `deleted` | `git.push`, `git.branch.delete.remote` |
| `ACT.GIT.WORKTREE_ADDED` / `_REMOVED` | `path` | `worktree.create`, `worktree.remove.clean` |

### Turn-level facts

These carry `actionId: "model.turn"`, `decision: "auto"`, `decidedBy: "tamma"` and `toolCallId: null`.

| type | fields |
|---|---|
| `ACT.SESSION.STARTED` | `harnessSessionId` (the provider's session id) |
| `ACT.SESSION.ENDED` | `status` (`completed`, `failed`, `cancelled`), `durationMs`, `toolCalls`, `observationsSkipped` (tool calls after the read budget) |
| `ACT.MCP.CONFIGURED` | `servers`: `[{name, program}]` Tamma gave the turn (the turn's own, then the hub's defaults), `more` |
| `ACT.MCP.STATUS` | `servers`: `[{name, status}]` as the provider reported them (`connected`, `failed`, `needs-auth`, …), `more` |
| `ACT.PLUGINS.LOADED` | `plugins`, `skills`, `slashCommands`, `agents`: each `{names, more}`, plus `tools` (a count) |
| `ACT.SANDBOX.CREATED` | `sandbox`: `{backend, purpose, network, writes: ["run folder", "scratch folder"], extraReadRoots, writableFiles}`, `verified` |
| `ACT.SANDBOX.BYPASSED` | (on a tool call) the call asked to run without the sandbox; `honored: false`, because Tamma never turns its sandbox off for one command; carries that call's decision |
| `ACT.SANDBOX.REMOVED` | the turn's sandbox was torn down |

## Tamma's own acts

What Tamma itself does outside an agent's tool call is recorded too: every program it starts,
including its own git runs (checkpoints, worktrees, merge back, hooks), dev-run checks and
previews, dependency installs, the agent CLIs it launches, terminals, `ps`/`lsof` probes, and
the background service the Desktop app starts. The recorder is `crates/tamma-core/src/act_own.rs`.
Call sites never record by hand; the shared helpers do:

- `tamma_core::process::Cmd` is `std::process::Command` with one difference: `spawn`, `output`,
  `status`, their `_retrying` forms, `exec` and `spawn_std` (for a process group or `pre_exec`)
  each record the act before the program starts. Production code has no other way to start a
  program: `crates/tamma-store/tests/act_sites.rs` fails on a raw `Command::new`.
- The git runner (`tamma_git::Git::cmd`) builds every command on `Cmd`.
- A terminal's PTY records through the same act (`tamma_core::process::started`).

These events carry the fields every act event carries, with `decision: "auto"`,
`decidedBy: "tamma"`, `actor: "tamma"`, `turnId: null` and `toolCallId: null`. `workflowId` and
`threadId` (and their tags, with `projectId`) name the run when the thread doing the work is
scoped to one (`act_own::scope`), else `null`. `level` is the action's level in the shipped
matrix (`null` for a plumbing id).

### `ACT.PROCESS.STARTED`

| field | meaning |
|---|---|
| `program` | The program's bare name (`/usr/bin/git` → `git`, `git.exe` → `git`). |
| `subcommand` | Git's subcommand (after `-c`, `-C` and other global options), or the first argument when it is a lower-case word (`gh pr` → `pr`); else `null`. |
| `argc` | How many arguments it got. The arguments themselves are never recorded: they can carry a prompt, a commit message, a script or a token. |
| `cwd` | The folder it ran in, shown as paths are (home as `~`, other absolute paths redacted), or `null`. |

The action id: a git subcommand's own (`status`/`diff`/`log`/… → `git.read`, `commit` →
`git.commit`, `worktree add` → `worktree.create`, `push` → `git.push`, `fetch` → `git.fetch`, …;
the map is `git_action` in `crates/tamma-core/src/process.rs`, and a test checks every id against
the matrix). Otherwise the one the call site names (`model.turn` for an agent CLI, `test.run` for
a project check, `preview.run`, `deps.install`, `human.channel` for a terminal the person opens),
else `shell.run.local`. The act is recorded before the program runs, so a program that hangs or
is killed is still recorded; its exit is an outcome, not an act, and stays with the caller's own
events.

### How own acts reach the store, and what bounds them

- **Never blocking.** `act_own::record` puts the event on a bounded queue (8192) and returns. One
  writer thread appends queued events to the event store in batches (one transaction each). A
  full queue drops the event and counts it; the next event written carries `dropped: n`.
- **No recursion.** The sink (the store's append) runs only on the writer thread, and `record`
  on that thread returns at once. So the event store's own write path (its SQLite writes, its
  blob files) never records an act, and recording can never feed itself.
- **Coalescing.** Each act has a key: program, subcommand, action id, folder, and the run it
  belongs to, so a storm in one checkout or run never hides acts in another. Acts whose action
  level is above 40 (pushes, resets, removals) are never coalesced. A key passes 10 events
  one by one per 10-minute window. Past that, the window's acts are folded into one event (the
  latest one, with `coalesced: n`) written when the window ends, and the storm goes on in a
  window twice as long with no new burst, up to 24 hours. A quiet window ends the storm. So a
  poll loop that never stops writes about one event a day; ordinary acts pass one by one. At most
  4096 keys are tracked; acts on new keys past that are counted (`overflow: n` on the next event).
- **High-frequency sites this folds**: the checkout reads after each agent tool call (`git status`,
  `git for-each-ref`, …, `observe.rs`), the run-ports `lsof`/`ps` snapshots, the daemon's memory
  samples (`ps`/`tasklist`, `telemetry.rs`), the peer checks on each native-host connection
  (`ps`/`lsof`, `ipc/native.rs`, `ipc/governance.rs`), the Desktop app's service check
  (`daemon_service.rs`) and the terminal process table (`tamma-pty/src/process.rs`).
- **Where no store is.** In a process without the event store (the Desktop app, the `tamma` CLI
  and the `tamma mcp` server it runs for agents), `record` returns without recording until a
  sink is installed there; see [ACT-SITES.md](ACT-SITES.md).

## Volume

Act events are bounded so store A can keep them forever:

- 2 events per tool call, plus at most one `FILES.CHANGED` and one event per git act it caused;
- path lists capped at 50 with a count, other lists at 50, names at 120 characters, every string
  at 300 (checked when written);
- at most 400 checkout reads per turn, each git command bounded in time and output;
- no payload field holds content;
- read-only tools trigger no checkout read.

Act events are not in the Desktop's projected types or the Activity feed's allowlist, so neither
the feed nor chat shows them. They're for history and for #525's own-events tool. A reader of a
thread's own events should exclude `PROVIDER_RUN.TURN.STREAMED` by default (it's stream
plumbing; its `tool_call_*` chunks are superseded by `ACT.TOOL.*`).

## What each provider lets Tamma see

Tool calls: every driver reports each tool call's start and end, so every provider's tool calls
get `ACT.TOOL.*`. The table covers what else each stream exposes, as Tamma's drivers parse it
today.

| provider (driver) | MCP tool calls | MCP server lifecycle | plugins / skills / hooks / extensions | can't be seen |
|---|---|---|---|---|
| Claude Code (`claude`, stream-json) | Yes: `mcp__server__tool`, including servers Claude loaded on its own | `ACT.MCP.STATUS` from the `system`/`init` message: each server's name and status (connected, failed, needs-auth). Later changes during a session aren't in the stream. | `ACT.PLUGINS.LOADED` from `system`/`init`: plugins, skills, slash commands, sub-agents by name, tool count. A skill or slash command used is seen only if it shows as a tool call (`Skill`, `Task`). | Hooks: the stream doesn't report hook runs. Plugin install, enable or update happens outside the turn. Version numbers aren't in `init`. |
| Codex (`codex`, app-server) | Yes: `mcpToolCall` items as `mcp:server/tool`, with error status | Not parsed: Tamma's driver reads no MCP startup notifications | None in the protocol Tamma reads | Skills, plugins, hooks; MCP startup and failure |
| OpenCode (`opencode`, JSONL / serve bridge) | As tool parts, under OpenCode's own tool name | No | None parsed | MCP lifecycle, plugins |
| Pi (`pi`, RPC) | As tool executions | No | Extension UI requests are answered (cancelled), not recorded as events | Which extensions are loaded |
| Cursor (`cursor-agent`, stream-json) | As tool calls | No (the `system` message isn't parsed for servers) | None | MCP lifecycle, rules |
| Gemini CLI (`gemini`, stream-json) | As `tool_use` | No (`init` carries the session and model only) | None | Extensions, MCP lifecycle |
| Antigravity, Grok, ACP registry (`acp`) | As `tool_call` updates; named by their free-text title, not by server and tool | No | Tamma links the person's skills folder for Antigravity (`antigravity_skills.rs`); which skills a turn loads isn't reported | MCP lifecycle, skills used, hooks |
| HTTP API drivers (`http_api`) | No MCP | No | No | Not applicable |

Tamma's own MCP server (`tamma mcp`): `ACT.MCP.CONFIGURED` names it for every turn that has it.
Each call shows as `kind: "tamma"` with the tool name (and `targetThreadId` for thread tools), for
every provider. The contract test enumerates `tamma_mcp::TOOLS`.

## Git: what can't be detected

The repo-derived events read the repository, not commands. That makes them independent of how
the act was done, and limits them to what the repository records:

- **Push without a remote-tracking ref.** A push to a URL, to a remote with no fetch refspec, or
  of a tag leaves no local trace. The shell command line (`ACT.TOOL.*`) is the only record.
- **A fetch that changes nothing** still rewrites `FETCH_HEAD`, so it's recorded with empty `refs`.
  A fetch with `--no-write-fetch-head` that moves refs looks like a push. Rare, and the command
  line tells them apart.
- **Pop or drop.** `git stash pop` and `git stash drop` both shorten the stash reflog. A pop also
  shows its restored files in `ACT.FILES.CHANGED`.
- **Reflog off** (`core.logAllRefUpdates=false`) or expired: commits, branches and resets are
  still seen from refs, but `via` falls back to `commit` / `merge`, and merges vs. resets of the
  current branch are told apart by ancestry only.
- **Revert vs. commit** relies on the reflog message (`revert:`); without it a revert is `via: commit`.
- **Acts undone within one tool call** (commit then reset back) leave refs unchanged. The reflog
  shows them, but only net ref movements become events.
- **Parallel tool calls.** Changes are attributed to the call whose end observed them. When a
  harness runs several tools at once, a change may be attributed to a sibling call.
- **Outside the checkout.** Files changed outside the turn's working folder aren't read: the
  command line is the record. Ignored files (`.gitignore`) aren't listed.
- **Tamma's own git acts outside a turn** (workflow commit steps, merge-back, checkpoint restore)
  aren't observed this way. Each git command Tamma runs is `ACT.PROCESS.STARTED` with the
  subcommand's action id ([Tamma's own acts](#tammas-own-acts)), and the act keeps its family
  event (`REPO.COMMIT_PUSH.RECORDED`, `THREAD.TRANSFER.COMMITTED`, `CHECKPOINT.*`, `WORKTREE.*`).

## Sandbox: what can't be detected

A denied operation inside the OS sandbox (a blocked write, network connection or exec) shows only
in the command's own output, which is content. No backend reports denials to Tamma as structured
data, so act events don't name them. The command's `exitCode` and `status: error` are the record.
