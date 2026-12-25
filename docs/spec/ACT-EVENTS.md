# Act events (`ACT.*`)

The event contract for what agents and Tamma *do*. Source of truth in code:
`crates/tamma-core/src/act_events.rs` (types, fields, bounds, content check). This page and that
module change together. Coverage per action id is in [ACT-EVENTS-COVERAGE.md](ACT-EVENTS-COVERAGE.md);
every place in the code that spawns, writes or calls out is in [ACT-SITES.md](ACT-SITES.md).

## The rule

**Everything an agent or Tamma does is recorded, and no secret is.** Store A is local, so an act
event names what tracing needs: the program and its redacted command line, the paths, the web
host and path, the commit shas, branches and remote names. What can hide a secret never reaches
it: URL credentials, query strings and fragments, environment values, and the values of options
that carry a credential (see "Command lines" below). Every string kept also passes the existing
secret redaction (`tamma_core::redact`).

**Act in store A, content in store B.** An act event never carries content: command output, file
contents, diffs, request or response bodies, prompts, inline code, heredoc bodies, commit and tag
messages, search patterns and queries, or a harness's free-text titles. Sizes (`inputBytes`,
`outputBytes`) stand in for content. That content belongs in the context store (store B, #525),
which joins to these events by `workflowId`, `threadId`, `turnId` and `toolCallId`. A name a
harness reports (a tool, a server, an agent type) is kept only when it is an identifier (letters,
digits and `_ . : / + -`, at most 120 characters), and is `null` otherwise.

| content | where it goes |
|---|---|
| command output, a tool's result, `turn_finished` output | store B |
| file contents, diffs, patches | store B (the act names the paths) |
| inline code (`python -c`, `node -e`, `bash -c` beyond its command line), heredoc and here-string bodies | store B (shown as `<arg>`, or left out) |
| commit, tag and PR messages; request bodies | store B (shown as `<arg>`) |
| prompts, search patterns and queries | store B (the act names the tool) |

**Small, and checked when written.** `act_emit` passes every event through
`act_events::sanitize` before it is stored. Each type has a field allowlist (`allowed_fields`). A
field outside it, a field with a content key (`content`, `output`, `diff`, …) at any depth, a
string longer than 300 characters, or a list longer than 50 items is removed. Then, while the
payload is over 4 KB as JSON, its largest optional field is removed. `dropped` lists every name
removed. A correct recorder never sets `dropped`; the contract test asserts that it is absent.
See "Size" below.

**Never leaves the computer.** A paired remote (Saqr `events.resume`) hears only of the
remote-visible families (`REMOTE_EVENT_FAMILIES`: projects, threads, tasks, approvals, workflows,
…), and of each such event only its `seq`, `type` and subject (`REMOTE_EVENT_FIELDS`). No `ACT.*`
or `PROVIDER_RUN.*` event is remote-visible, and the test
`a_remote_receives_only_the_allowed_fields_of_allowed_families` holds both lists. Adding `ACT.*`
detail to what a remote hears needs the owner's decision.

**Permanent.** Act events live in store A, Tamma's event store (`dcb_events` / `dcb_event_tags`),
which is never deleted, pruned, compacted or expired (see
[EVENT-SOURCING-AND-WORKFLOWS.md](../architecture/EVENT-SOURCING-AND-WORKFLOWS.md#the-event-store-is-never-deleted)).
That is why they are bounded: they must stay small enough to keep forever.

## Who emits them

The shared live-turn registry (`crates/tamma-providers/src/turns/act_log.rs`) emits them for every
turn of every provider: Claude, Codex, OpenCode, Pi, Cursor, Gemini, Antigravity and the other ACP
harnesses, the HTTP API drivers, and Tamma's own Orchestrator chat. Every driver turns its stream
into the same `ToolCallStarted` / `ToolCallCompleted` events, and the registry records each one,
so no tool, by any name, is left out.

Repo-derived acts (the files a call changed, `ACT.FILES.CHANGED`, `ACT.GIT.*`) come from reading the checkout itself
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
- The turn's first read, before any tool runs, is what later reads compare with. When it finds
  no checkout at the turn's folder (or the turn has none), `ACT.SESSION.ENDED` carries
  `checkout: "none"` and calls record no file or git act. When the folder is in a checkout that
  git can't read (or refuses), it carries `checkout: "unreadable"`; each later call reads again,
  and every call before a read works records the unread marker. The first read that works
  becomes the one later reads compare with, so its own call's changes stay unknown and it
  records the marker too.
- A turn reads its checkout after at most 400 tool calls. Later calls record `observed: false`,
  and `ACT.SESSION.ENDED` counts them in `observationsSkipped`. The turn's end still reads once.

After each tool call that may change something (every tool
but the read-only ones: `Read`, `Grep`, `Glob`, `LS`, web fetch and search, todo lists), Tamma
runs one `git status`, one `git for-each-ref`, and reads the reflog, `FETCH_HEAD` and the worktree
list. It compares that with the previous read and records the difference against that tool call:
the files it changed on its own `ACT.TOOL.COMPLETED` (`changed`), and each git act as an event of
its own. The turn's end reads once more (no `toolCallId`), so a turn that is cut off still records
what it changed. Changes made by shell commands (`sed`, `git commit`, a build) are caught the same way
as `Edit`.

## Fields every act event carries

| field | meaning |
|---|---|
| `workflowId` | The run. |
| `turnId` | The live turn. |
| `toolCallId` | The harness's tool call id. `STARTED` and `COMPLETED` pair up by `turnId` and `toolCallId` (a harness's ids are unique only within its session), and repo-derived events name the call they followed. `null` for turn-level facts, for what the turn's end read, and for a call whose harness gave it no id (an empty one): such a call can't be paired, and a reader treats its events as unpaired. |
| `dropped` | Only when the write-time check removed something: the names of the fields it removed. |

Every payload has `turnId`; the contract test checks the required fields per type
(`missing_fields`).

**Defaults are left out** (`tamma_core::act_events::slim`, read back by `envelope` and
`sandboxed`). A writer stores none of these, and a reader fills them in:

| left out | read as |
|---|---|
| any field whose value is `null` (but a start-less completion's `toolName`) | `null` |
| `workflowId` when the `threadId` tag names it (the tag itself, or its part before the first `:` for a stage's sub-thread) | from the tag |
| `decision: pending` on `ACT.TOOL.STARTED`; `decision: auto` on every other type that carries one | that default |
| `decidedBy: harness` on an event with the gate's fields | `harness` |
| `decidedBy: tamma` and `actor: tamma` on Tamma's own acts (`ACT.PROCESS.STARTED`, `ACT.STATE.*`, `ACT.WEB.REQUESTED`, `ACT.ACTS.DROPPED`) | `tamma` |
| `sandboxed: false` on `ACT.TOOL.COMPLETED` | `false` |

Events written before this (every field in full) read the same way, so readers never branch on
the form.

**One tag: `threadId`.** It is the delegated thread's id for a thread turn, the workflow's
sub-thread for a stage turn, else the workflow id (Orchestrator chat: its route).
`ACT.STORAGE.CLEARED`, which no thread does, has none. A thread's own
acts are one tag query (`threadId = …`, type prefix `ACT.`). A tag costs about 118 bytes stored,
so the other ids are payload fields, not tags; a run's or turn's acts are found through its
threads. Older events aren't retagged.

**The gate's fields**, only where they are new:

| field | meaning |
|---|---|
| `actionId` | The action id (`action-matrix-v2.toml`). For a tool call, the one Tamma's gate uses: `ReadPolicy::classify_decision`, through `decision_meta`, the same function the approval uses. A tool the gate doesn't know is `tool:unknown`, as the gate records it. For repo-derived events, the act's own id (`git.commit`, `git.push`, `fs.write`, …); `toolActionId` keeps the tool call's. |
| `level` | The action's effective autonomy level (101 = always ask). |
| `decision` | `auto` (ran without asking a person), `asked` (a person allowed it), `denied` (refused by Tamma, a person, or a timeout). `pending` appears only on `ACT.TOOL.STARTED` when the harness reports the call before asking Tamma; `ACT.TOOL.COMPLETED` always carries the final answer. `unknown` when the turn dropped gate answers past its bound (256 unanswered), so a call with none on record may have had one. This holds for the rest of the turn: once any answer was dropped, every later call with no answer on record reads `unknown`, since the dropped one may have been its. |
| `decidedBy` | `tamma` (Tamma's gate decided, or a person answered its card), `orchestrator` (an agent's ask the Orchestrator answered itself, bound by a rule: `decision` is `auto` when it allowed and `denied` when it refused; no person was asked, see [AGENT-ASKS.md](AGENT-ASKS.md)); a change a read-only step's run makes to the worktree is recorded as `STEP.WORKTREE.CHANGED`, see the same page, `harness` (the provider ran it without asking Tamma: its own allowed tools), or `unknown` (with `decision: unknown`). |

| event | gate fields |
|---|---|
| `ACT.TOOL.STARTED`, `ACT.FILES.CHANGED`, `ACT.GIT.*`, `ACT.SANDBOX.BYPASSED`, `ACT.STORAGE.CLEARED` | all four (the files on a completion's `changed` share the call's) |
| `ACT.TOOL.COMPLETED` | `decision` only (the final answer; the rest is on its start). A completion with no recorded start carries all four and `toolName`. |
| turn-level facts (`ACT.SESSION.*`, `ACT.MCP.*`, `ACT.PLUGINS.LOADED`, `ACT.SANDBOX.CREATED`) | none |
| Tamma's own acts (`ACT.PROCESS.STARTED`, `ACT.STATE.*`, `ACT.WEB.REQUESTED`, `ACT.ACTS.DROPPED`) | `actionId` and `level`, with `decision` and `decidedBy` restored by `full` ([below](#tammas-own-acts)) |

The agent's `role`, when the turn has one, is on `ACT.SESSION.STARTED` only.

## Types

### `ACT.TOOL.STARTED` / `ACT.TOOL.COMPLETED`

One pair per tool call.

`STARTED` carries `toolName`: the harness's tool name when it is an identifier, else `null` (ACP
harnesses name a call by a free-text title, which is content). In a workflow's turn it also names
where the call ran, for timing: `stageId` (the stage, `TurnSpec::stage_id`, bound by the owning
runtime) and `phase` (the step within it, `TurnSpec::phase`), each only when the turn has one and
it is a name without spaces (`name_of`: letters, digits and `_ . : / + -`, at most 120
characters). `COMPLETED` repeats neither: it pairs with `STARTED` on `turnId` and
`toolCallId`, and both have the workflow (`workflowId`, or the `threadId` tag that names it:
`envelope`). A completion whose start was never recorded carries `stageId` and `phase` itself,
since no start says where it ran. A tool's time is its pair's: `STARTED`'s and `COMPLETED`'s
recorded times, and `durationMs`. It also carries `inputBytes` and the act. Fields are read only from the input fields named here, never from the whole input:

| `kind` | fields |
|---|---|
| `shell` | `program` (the first program run, after env assignments and `sudo`/`env`; `null` when it isn't a plain name), `command` (the redacted command line, at most 300 characters: see below), `cwd`. A call whose input has no command field records neither. |
| `file_write` / `file_read` | `paths` from the input's path fields (`file_path`, `path`, `notebook_path`, a patch's changed paths, ACP `locations`; never a search pattern, `target` or `destination`), relative to the checkout (outside it home folders become `~` and other absolute paths are redacted). At most 50 paths and 2 KB; `more` counts the rest. |
| `search` | none (patterns are content) |
| `web_fetch` | `scheme`, `host`, `path` (`/<arg>`, or `/` when the URL has none: a path can be a secret, as in command lines), `hostClass` (`loopback`, `lan`, `metadata`, `rebind`, `public`, `unknown`: the gate's own `classify_host`). Never the URL's credentials, path, query or fragment. A URL with no host Tamma can read (`file:`, `data:`, no scheme, or one that doesn't parse) records only `kind`. |
| `web_search` | none (the query is content) |
| `mcp` | `server`, `tool` (Claude `mcp__server__tool`, Codex `mcp:server/tool`) |
| `tamma` | `server: "tamma"`, `tool`, `targetThreadId` when the tool names another thread (reading another thread's history is recorded this way) |
| `agent` | `agentType` (a sub-agent / Task spawn) |
| `todo` | `items` (a count) |
| `other` | none |

### Command lines

`act_events::shown_command` is **default deny**: it shows what tracing needs and nothing that
could be a secret or content. It reads the whole input as a shell would: quotes may span lines,
a `#` comment runs to the end of its line, and a newline is a `;`.

**Shown:**
- each program, when its name is plain (letters, digits, `-_./+~^`; a word with `@` or `:` is a
  login, a URL or a drive, never a program);
- operators (`|`, `&&`, `;`) and redirections, with a redirect's file;
- option names (`--force`, `-u`, `--title`). A cluster of short options is shown whole only
  when every letter is a known flag of that program (`ls -la`, `rm -rf`); otherwise only its
  first letter (`-p<arg>`). A count given to `head` or `tail` (`head -20`, at most 4 digits) is
  shown whole; any other option starting with a digit is `-<arg>` (it may be a PIN);
- an environment variable's name, and the name in an argument such as `make NAME=value`;
- URLs as their scheme and host (and port); the path is `/<arg>` (`/` when there is none), since
  a path can be a secret (a webhook's, a signed link's). Never credentials, query or fragment. A
  web fetch tool call records the same host and path, in separate `host` and `path` fields;
- these argument positions, and only when the word is plain:

  | program | shown |
  |---|---|
  | `git` | a known subcommand, then refs, paths and remote names (`git push origin main`) |
  | `ls`, `cat`, `rm`, `cp`, `mv`, `mkdir`, … | paths |
  | `cargo`, `npm`, `pnpm`, `make`, `docker`, `gh`, `uv`, … | the subcommand (or `make`'s target) |
  | `npm`, `pnpm`, `yarn` `run` | the script's name, when it is lower-case |
  | `cargo … -p` / `--package` | the crate's name, when it is lower-case |
  | `ssh`, `mosh` | the destination's host |
  | `python`, `node`, `bash`, … | the script's path |

  An argument after an option that may have taken it as its value is not shown. A login is
  hidden (`<arg>@host`), as is a login's scp-style path (`<arg>@github.com:<arg>`) and
  another user's home (`~name/…` is `<arg>`). An scp-style path with no login (`host:path`), a
  word with more than one `@`, and one with a `:` before its `@` (`user:password@host`, or a path
  holding `@`) are `<arg>`. A word holding a backslash is never read as a URL (a URL parser takes
  a backslash for a path separator: `https://u:1234\@h` would show `u:1234` as a host and port).
- the program a prefix runs (`sudo`, `env`, `timeout`, `xargs`, `nice`, `time`, …), read by
  the same rules, with a prefix option's plain value (`sudo -u root`, `timeout 30`).

**Everything else is `<arg>`:** every option value (`curl -u <arg>`, `--password <arg>`,
`--token=<arg>`), every other argument, environment values (quoted or not), search patterns
(`grep`, `rg`, `sed`, `find -name`, `git log --grep`, `git grep`), a script's arguments,
and the words of a command another program runs (`docker exec`, `find -exec`,
`cargo run --`, `npx`). A shell's `-c` script, `python -c`, `env -S` and
`git rebase --exec` are content: only that a script ran is kept. A word that expands a command
or a parameter (`$(…)`, backticks, `<(…)`, `${…}`) is one word and never shown. Where it ends is
read only through plain content (letters, digits, blanks, `-_./=:,+@%^~*!?[]` and its own
brackets, as in `$((1 + 2))`); anything else inside it (a quote, an escape, another expansion,
a comment, a heredoc, a newline, an operator, `case` anywhere as a run of letters) may hold a
close of its own, so it runs to the end of the input. A heredoc's body ends only at a line that
is exactly its delimiter (after leading tabs, for `<<-`), with or without an fd before it
(`3<<EOF`, `10<<-EOF`; `0<<<word` is a here-string). In an unquoted delimiter's body a line
ending in an odd number of `\` joins the next one (an even number is escaped backslashes), so
that next line doesn't end the body; a later delimiter line does. Lines that join into the
delimiter (`EO\⏎F`) end the body in bash and zsh but not in dash, so such a body runs to the end
of the input. Only a space or a tab separates words, so
a delimiter followed by another blank (a non-breaking space) ends only at a line spelled so.
Every other character, a control or BiDi character included, is part of its word as it is to the
shell, and such a word is never shown: it neither joins two words nor splits one
(`API_KEY=\x1bSECRET make` is `API_KEY=[REDACTED] make`, `echo\x0bSECRET` is `<arg>`). That
includes a `\r`, so a heredoc opened by a `\n` line doesn't end at `EOF\r`, and two different
control characters never spell the same delimiter. A line continuation (`\` then `\n`) is
removed before words and operators are read, inside an operator too (`<\⏎<EOF` is `<<EOF`). A
`\` before a CRLF is none: it escapes the `\r` (bash, zsh and dash alike), so `<<EO\` CRLF opens
a delimiter holding a backslash. Its author meant a continuation, though, so what the shell
reads after it isn't what was meant (`curl -u \` CRLF `SECRET` runs `SECRET` as a program): no
word after it is shown.
ANSI-C quoting holding a backslash (`$'it\'s'`) runs to the end of the input, as does a
heredoc whose delimiter holds a backslash (`<<\EOF`, `<<'E\OF'`) or a `$` (`<<$EOF`, `$'EOF'`,
`$"EOF"`). A
word holding a backslash is never shown, quoted or not: a backslash may be a Windows path's
separator (`C:\Users\<name>\…`) rather than an escape. An assignment before the program needs a
variable's name (`NAME=value`); any other word with `=` there is `<arg>`. After `--`, `find -exec`, a git
subcommand that isn't a refs-and-paths one (`config`, `grep`, `credential`, `bisect`,
`submodule`, an alias), and a script or destination, nothing more is shown. Heredoc bodies and
comments are left out.

Then the checkout becomes `.`, home folders `~`, the line passes the secret redaction, and it is
clipped to 300 characters. For example (with angle brackets for the values written):

| written | recorded |
|---|---|
| `curl -u <login> 'https://<login>@api.vendor.example/v1?sig=<s>#f'` | `curl -u <arg> https://api.vendor.example/<arg>` |
| `git commit -am '<message>'` | `git commit -a<arg> <arg>` |
| `git push origin main --force` | `git push origin main --force` |
| `ls -la src \| wc -l` | `ls -la src \| wc -l` |
| `bash -lc "<script>"` | `bash -lc <arg>` |
| `docker exec c curl -u <login> https://h.example/x` | `docker exec <arg> <arg> -u <arg> https://h.example/<arg>` |
| `grep -rn <pattern> src` | `grep -r<arg> <arg> <arg>` |
| `ssh -i <key> deploy@build.vendor.io '<remote command>'` | `ssh -i <arg> <arg>@build.vendor.io <arg>` |
| `C:\Users\<name>\bin\tool.exe -v` | `<arg> -v` |
| `npm run build && cargo test -p tamma-core` | `npm run build && cargo test -p tamma-core` |
| `cat "$(<command>)"` | `cat <arg>` |
| `cat <<'EOF' > notes.txt` + body + `EOF` | `cat << EOF > notes.txt` |

`COMPLETED` carries `status` (`ok`, `error`, `denied`, or `cut_off` when the turn ended first),
`durationMs`, `outputBytes`, `exitCode` (when the harness reports one: Codex `exitCode`, Claude's
`Exit code N` on a failed command; otherwise `null`), `sandboxed` (Tamma's verified OS sandbox
confined the turn and the call didn't ask to leave it), and `observed` (`true` when the checkout
was read after the call, `false` when the turn's read budget was spent, `null` for a read-only
tool or a call cut off at the turn's end). When that read found files the call changed, it also
carries `changed: {files, more?, truncated?}` (see below).

A completion whose start Tamma never saw is still recorded as `COMPLETED`, with `toolName: null`
(kept, though nulls are otherwise left out: it marks the call as having no recorded start), no
`durationMs`, and the gate's decision for that call if there was one (else `tool:unknown`
at level 101). Tamma keeps at most 256 open calls and 256 gate answers per turn, dropping the
oldest; a completion past that is recorded the same way.

### Changed files: `changed` on `ACT.TOOL.COMPLETED`, or `ACT.FILES.CHANGED`

A file list is `[{path, kind, from?}]`, where `kind` is `created`, `modified`, `deleted`,
`renamed` (with `from`) or `restored` (back to its committed state), at most 50 entries. Files
committed in the same tool call are named by the commit instead. Which event carries the list:

| case | carried by | fields |
|---|---|---|
| the read after a tool call found changes | that call's `ACT.TOOL.COMPLETED`, as `changed` | `files`; `more` (how many were left out) only when some were; `truncated` only when `git status` output was larger than 8 MiB. The total is `files` plus `more`, and the action is `fs.delete` when every file is deleted, else `fs.write`, so neither is stored. |
| the turn's end found changes (a call cut off, or a change after the last call) | `ACT.FILES.CHANGED`, with no `toolCallId` | `files`, `count` (the total), `more`, `truncated`; `actionId` `fs.write` or `fs.delete` as above |
| the checkout couldn't be read after a call (a refused or changed git folder, a timeout, a failed command), or no read yet to compare with, because the turn's first read failed | `ACT.FILES.CHANGED` for that call | `files: []`, no `count` (unknown), `more: 0`, `truncated: true` |

`tamma_core::act_events::changed_files` reads either form the same: the files, the total, whether
it was cut, and the action. A completion that changed nothing carries no `changed`. Events
recorded before this rule have an `ACT.FILES.CHANGED` for each call's changes, and read the same.

### `ACT.GIT.*`

| type | fields | action id |
|---|---|---|
| `ACT.GIT.COMMITTED` | `sha`, `parents`, `branch`, `via` (`commit`, `amend`, `merge`, `cherry-pick`, `revert`, `rebase`, `pull`). One event per new commit, oldest first, at most 50 per moved branch; when more were made, the first listed carries `truncated: true`. No message. | `git.commit`, `git.commit.amend`, `git.merge.local`, `git.cherry_pick`, `git.rebase`, `git.pull` |
| `ACT.GIT.BRANCH_CREATED` | `branch`, `sha` | `git.branch.create` |
| `ACT.GIT.BRANCH_DELETED` | `branch`, `sha` | `git.branch.delete.local` |
| `ACT.GIT.BRANCH_SWITCHED` | `from`, `to` (`null` = detached), `sha` | `git.switch.ref` |
| `ACT.GIT.MERGED` | `branch`, `from`, `sha`, `fastForward` | `git.merge.local` |
| `ACT.GIT.REBASED` | `branch`, `from`, `sha` | `git.rebase` |
| `ACT.GIT.RESET` | `branch`, `from`, `sha` (a branch moved to a commit that doesn't descend from where it was, or a reflog `reset`) | the tool call's |
| `ACT.GIT.TAGGED` | `tag`, `sha`, `deleted` | `git.tag.local` |
| `ACT.GIT.STASHED` | `op` (`push`, or `drop`: a pop is a drop plus the files it brings back), `count` (`null` when the stash reflog couldn't be read) | `git.stash` |
| `ACT.GIT.FETCHED` | `refs`: `[{remote, branch, from, sha}]` (remote by name, never by URL) | `git.fetch` |
| `ACT.GIT.PULLED` | `branch`, `from`, `sha` | `git.pull` |
| `ACT.GIT.PUSHED` | `remote`, `branch`, `sha`, `deleted` | `git.push`, `git.branch.delete.remote` |
| `ACT.GIT.WORKTREE_ADDED` / `_REMOVED` | `path` | `worktree.create`, `worktree.remove.clean` |

### `ACT.STORAGE.CLEARED`

One per item a Storage page clear acts on (`crates/tammad/src/storage.rs`, `ClearAct`): Tamma's
own act, outside any turn. `workflowId`, `turnId` and `toolCallId` are `null`, and it carries no
`threadId` tag (no thread did it); a reader finds them by type. `STORAGE.CLEAR.COMPLETED` still
sums up the whole clear.

| field | meaning |
|---|---|
| `op` | `removed` (a file, folder or worktree checkout), `emptied` (a folder kept, its contents gone: a tool's cache) or `truncated` (a log emptied in place) |
| `path` | The item, relative to Tamma's folder (else the home folder as `~`, other absolute paths redacted): `shown_path` |
| `category` | Instead of `path`, for a build cache (`cache.clear.rebuildable`, `cache.clear.package_global`): `cargo_target`, `node_modules`, `web_build`, `cargo_shared_build`, `xcode_derived_data`, `cargo_registry`, `pnpm_store` or `gradle_caches`. A build cache's events never carry a path |
| `bytes`, `files` | What it freed, measured before and after; for an item that failed part way, what did go |
| `status` | `ok`, `partial` (failed after freeing some) or `failed` (freed nothing: refused, or a worktree with uncommitted work) |

Gate fields: `actionId` is the clear's action (`storage.clear.logs`, `cache.clear.rebuildable`, …), `level` its effective
level (`null` when the policy couldn't be read), `decision` `asked` (the person confirmed the
preview in Tamma Desktop) or `auto` (the autonomy policy ran it), and `decidedBy` `tamma`. An
item the gates keep (its run came back, an agent started) isn't acted on and records nothing.

### `ACT.STATE.WRITTEN`

One per write of one of Tamma's own state files. Two kinds of write record it:

- **A whole file, all or nothing** (`crates/tamma-providers/src/persist.rs`,
  `write_bytes_atomic`): the provider hub's `providers/state.json` after every change, and the
  copy kept before an upgrade moves its role rankings. The file is written to a temporary file,
  fsynced, and renamed over the old one.
  The same for the published flows kept on this computer
  (`crates/tamma-workflows/src/flow_store.rs`, `write`).
- **One line appended to a held-decision file** (`crates/tamma-workflows/src/held_record.rs`):
  an allowed held call's line in `held-decisions.journal`, and a parked record's line in
  `held-decisions.parked`. A journal append is **not fsynced**: the answer never waits for the
  disk, so a machine crash or power loss can lose the line (a killed process cannot). A failed
  journal append is cut back to the length the journal had before it. A parked line is fsynced;
  when the fsync fails the line may still be in the file, and the retry syncs it without writing
  it again. A parked write that fails part-way is cut back, as a journal append is.

Not recorded, by design: the journal's truncation once all its records are in the store
(`written`) and its rewrite at start (`rewrite_journal`). Neither adds a decision: one drops
lines whose records the store already holds (each with its `DECISION.AUDIT.MADE`), and the
other writes back the same whole lines, dropping only unreadable ones (logged at WARN with
their count).

Tamma's own act, outside any turn: `workflowId`, `turnId` and `toolCallId` are `null`, and it
carries no tag. What folds into a count (one event per window with `coalesced: n`) depends on the
kind of write:

- **Held-decision appends** fold writes of one file with one status, failures included (a park
  the disk keeps refusing is retried every 250 ms).
- **Whole-file writes** (`persist.rs`, the flow store) fold only successful writes of one file
  (the hub saves after every change). A failed write is never folded: each failure is its own
  event.

Either way, a failure never folds into a success.

| field | meaning |
|---|---|
| `file` | Held-decision appends only: `journal` or `parked` |
| `path` | The file, as an act event shows a path (`shown_path`: the home folder as `~`, other absolute paths redacted) |
| `bytes` | How many bytes were to be written |
| `status` | `ok` or `failed`; see below |

`status` by kind of write:

- **Whole file:** `ok` means the file now holds the bytes. `failed` means it was left as it
  was; the temporary file is removed, and when it cannot be, the write's error says so.
- **Journal append:** `ok` means the line was written, though not fsynced. `failed` means it
  was not kept: the journal was cut back.
- **Parked line:** `ok` means it is written and fsynced. A retry that finds its line already
  in the file (after a failed fsync) only syncs it, and records `ok` with that line's byte
  count. `failed` means the open, write or fsync failed. A write that fails part-way is cut
  back, so the file only holds whole lines; after a failed fsync the line may still be there.

Gate fields: `actionId` `fs.write`, `level` its level in the shipped matrix, `decision` `auto`,
`decidedBy` and `actor` `tamma` (stored small, as on Tamma's other own acts), and `coalesced` on
a folded burst. The file's content is never in the event.

### `ACT.STATE.REMOVED`

One per state file Tamma removes itself (`crates/tamma-workflows/src/flow_store.rs`, `remove`: a
saved flow version nothing uses any more, and a saved ETag the store refused). A clear on the
Storage page is `ACT.STORAGE.CLEARED` instead. It carries `path` and `status` (`ok`, or `failed`
when the file is still there) as `ACT.STATE.WRITTEN` does, the same ids and gate fields, and
`actionId` `fs.delete`. It is never folded.

A sweep is one event, not one per entry: at startup Tamma clears the folders turns that name
no folder were given and left behind (`crates/tamma-providers/src/hub.rs`,
`sweep_own_turn_folders`, `<state>/turn-scratch/turn-<uuid7>`). Its `path` is that folder,
and it adds `removed` and `kept` (entries still there after the sweep); `status` is `ok` when
none was kept, else `failed`. It never names what was in the folder. A sweep with nothing to
remove records nothing.

### `ACT.WEB.REQUESTED`

One per request Tamma itself sends to a web host, recorded when it is over. Today that is the
flow store (`crates/tammad/src/flow_store.rs`); the other network sites are still listed gaps in
[ACT-SITES.md](ACT-SITES.md). Outside any turn, with the same ids as `ACT.STATE.WRITTEN` and no
tag.

| field | meaning |
|---|---|
| `host` | The host only. Never the path, query, headers or credentials: an address can hold a secret |
| `purpose` | A fixed code for what was asked: `flows.index`, `flows.version` |
| `status` | `ok`, `unchanged` (a conditional request, and nothing new), `failed`, or `cut_off` (dropped before its end, as at a shutdown) |
| `httpStatus` | The answer's status, when one came |
| `reason` | Why it failed, a fixed code: `http`, `too_large`, `timeout`, `dns`, `refused`, `tls`, `other` |
| `bytes` | How many bytes were taken, when `ok` |

Gate fields: `actionId` `web.fetch`, `level` its level in the shipped matrix, `decision` `auto`,
`decidedBy` and `actor` `tamma`, and `coalesced` on a folded burst. Requests fold only with ones
of the same host, purpose, status and reason.

The hourly check of the flow index records this one small event also when nothing changed, as a
git fetch that changes nothing is recorded: about 24 a day. It writes no file and records no
other event then. A burst is bounded by the folding.

### Turn-level facts

These carry `toolCallId: null` and no gate fields.

| type | fields |
|---|---|
| `ACT.SESSION.STARTED` | `harnessSessionId` (the provider's session id), `role`, `cli`: the CLI the turn runs, by `kind`. `program`: `{kind, name, version, path}`, the program found as its driver finds it (the account's chosen program, else the driver's own on its PATH; on Windows the file an npm `.cmd` shim runs). `name` is the driver's name for it, never the file's. `version` is the kept `--version` reading, or `unknown` when none is kept, never empty: a turn never runs `--version`. Detection's reading is kept, and a missing, stale (5 minutes) or new-build reading is read again in the background for later turns. `path` is where it was found, the home folder shown as `~`, or `null` when it wasn't found. `bundled`: `{kind, name: "claude"}`, the Claude Agent SDK's own CLI, run when Tamma finds no `claude` to pass it; its version isn't read. `none`: `{kind}`, the account runs no CLI (an API account, or a local server such as Ollama or LM Studio). Absent on events written before it |
| `ACT.SESSION.ENDED` | `status` (`completed`, `failed`, `cancelled`), `durationMs`, `toolCalls`, `observationsSkipped` (tool calls after the read budget), `sandboxRemoved: true` when the turn's sandbox was torn down, `unchanged` (see below), `checkout` when the turn's first read had nothing to compare with: `none` (no checkout at the turn's folder) or `unreadable` (git couldn't read it; see "Who emits them") |
| `ACT.MCP.CONFIGURED` | `servers`: `[{name, program}]` Tamma gave the turn (the turn's own, then the hub's defaults), `more`, `hash` |
| `ACT.MCP.STATUS` | `servers`: `[{name, status}]` as the provider reported them (`connected`, `failed`, `needs-auth`, …), `more`, `hash` |
| `ACT.PLUGINS.LOADED` | `plugins`, `skills`, `slashCommands`, `agents`: each `{names, more}`, plus `tools` (a count), `hash` |
| `ACT.SANDBOX.CREATED` | `sandbox`: `{backend, purpose, network, writes: ["run folder", "scratch folder"], extraReadRoots, writableFiles, localServers, localServersUnavailable?}`, `verified`, `hash`. `localServers` is what every command of the turn gets for local servers (`net.listen.local`, never asked): `host_loopback` (macOS: listen, and reach this computer's loopback and Unix sockets in the run and scratch folders), `private` (Linux: the turn's own network, shared by its commands), `unsupported` (the sandbox doesn't limit commands' network), or `off` (the person's setting). `localServersUnavailable` (only then, with `localServers: off`) is the closed code for why the turn's commands got the plain sandbox although the setting is on: the turn's own network could not start (Linux) |
| `ACT.SANDBOX.BYPASSED` | (on a tool call) the call asked to run without the sandbox; `honored: false`, because Tamma never turns its sandbox off for one command; carries that call's gate fields |

**Configuration is stored once per thread.** The four configuration events carry `hash`, a
fingerprint of their body. When a later turn of the same thread has the same configuration, the
event is not written again: that turn's `ACT.SESSION.ENDED` lists it in `unchanged`
(`{"mcpStatus": "<hash>", …}`), which points back at the event that holds it. A change is written
in full. Tamma remembers the last 4096 thread and kind pairs.

### `DECISION.APPROVAL.REQUESTED`

Written when a tool call's approval card is put to a person; it is not an `ACT.*` type but uses
the same act fields and the same `sanitize`. It carries `requestId` (the key the answering
`DECISION.AUDIT.MADE` records too; `h:` and a fingerprint when too long), `turnId`, `toolCallId`,
`actionId`, `level`, `timeoutMs`, the act asked about exactly as `ACT.TOOL.STARTED` records it,
and:

| field | what |
|---|---|
| `reasonCode` | Why it asked, a closed code from the rule that fired: `dial`, `write_then_read`, `unknown_tool`, `always_asks`, `tool_input_unseen`, `no_checkout`, `outside_checkout`, `read_only_step`, `protected_dependency`, `shell_outside_checkout`, `git_outside_run`, `non_posix_shell`, `action_missing`, `container_unread`, `container_host`, `extra_permissions`, `check_changed`, `access_floor`, `spend_over_limit`. Every ask has one (a test sweeps tools, commands, roots and dials). It names the guard even when the audit's level is within the dial. |
| `shapeKey` | The request's normalised shape: per shell part its program, subcommand, option names (sorted; a count flag as `-<n>`), argument kinds (sorted) and action id, parts joined with ` \| `; otherwise the action id. `h:` and a fingerprint when long. Never a value, path or URL. One function in `tamma_decide::matrix::shape_key` builds it. A name that holds a credential or is a long hex string is `<other>`. It groups waits; it is not fine enough to remember a decision by: `rm -rf x`, `rm -fr x` and `rm -rv x` share a key (one-letter flags in a bundle are one `<other>` option). Remembered decisions need a finer key. |
| `stageId`, `phase`, `stepId` | Where in the run it asked, as the turn's usage record names them. |
| `role`, `workRole` | The role doing the step (the step's own role, else the turn's), and the work role the turn's routing role belongs to. |

`requestId`, `actionId`, `level`, `turnId` and `reasonCode` are never removed: the 300-character
filter skips them and the 4096-byte cap removes the act's target first. The person's answer is
the `DECISION.AUDIT.MADE` with `decider: user` and the same `requestId`; its `shape.parts` are the
request's. A reason typed with "Allow once" is kept on the turn's `approval_resolved` event,
redacted and capped as a deny reason is; it never reaches the audit.

### `DECISION.TARGET.MISSED`

A WARN event: a held tool call's rules decision took longer than its 100 ms target, measured from
gate entry. It is written in the same transaction as the call's `DECISION.AUDIT.MADE` (for an
automatic allow, by the writer after the answer), and the same miss is logged at WARN. It never
changes the outcome.

| field | what |
|---|---|
| `step` | The step whose allowlist the call was outside. |
| `toolCall` | The tool's name. |
| `actionKey` | The action id the call was classified as. |
| `outcome` | The rules' outcome: `proceed`, `refuse` or `escalate`. |
| `decisionMs` | The rules' own time, as on the audit. |
| `targetMs` | The target it missed. |

Tags: `projectId`, `workflowId` (the run id, or `standalone`).

### `DECISION.HELD.DENIED`

A held tool call was denied without a rules audit of its own, and its terminal row was written
before the denial was answered: the step was cancelled, the call's wait ran out (a lost claim,
or an ask that timed out), its run is no longer active, or it was refused before the rules ran
(a wake a workflow step may not schedule, the sandbox handshake nudge). It is written in the
same transaction as the row, and only when the row changed: a call already decided keeps its
row, and records nothing. A rules refusal and a person's answer have their
`DECISION.AUDIT.MADE` instead.

| field | what |
|---|---|
| `decisionKey` | The gate's decision key, as on the call's other records. |
| `state` | `refuse` or `expired`. |
| `reason` | The denial's fixed text, as the call was answered. |
| `decisionMs` | Time from gate entry to the denial. |

Tags: `projectId` and `workflowId` when the call's run is known; a held call outside a run has
neither.

### `DEVRUN.REFUSAL.UNCONFIRMED`

A fault in Tamma's own check, not an act: a coding step's guarded test files hashed differently
from the red tests the run is held to, and when Tamma compared the files themselves with red's
snapshot (and a file red's snapshot does not name with the file before the run), no file
differed (Tam-ma/tamma#875). The files are compared as the hash reads them: a source file by
its test code, line endings as LF (or whole bytes for a run hashed whole). Whenever the check
cannot be sure, it records nothing and the refusal stands: no base commit, an incomplete start
snapshot, a symlink where a guarded file is or was, a file that cannot be read, or a file whose
state before the run is unknown. On the local engine the step is judged by the held hash and
spends no attempt, and its receipt keeps its own hash with that fact; a remote engine gets the
step's own hash, and its policy decides. Written once per pair of hashes, in the transaction
that advances the run, with the run's common `DEVRUN.*` fields. It never carries file content,
and nothing is filed in the project's tracker.

| field | what |
|---|---|
| `check` | The refusal that did not stand: `red_tests_edited`. |
| `faultStage`, `faultStepSeq` | The step whose files were checked. |
| `heldSha256` | The red-test hash the run is held to. |
| `stepSha256` | The hash the step's files gave. |
| `files` | The guarded files red's record and the guarded list disagree on (redacted names, at most 50). |
| `fileCount` | How many files the two lists disagree on. |

Tags: `projectId`, `runId`, `workflowId`, as every `DEVRUN.*` event.

## Tamma's own acts

What Tamma itself does outside an agent's tool call is recorded too: every program it starts,
including its own git runs (checkpoints, worktrees, merge back, hooks), dev-run checks and
previews, dependency installs, the agent CLIs it launches, terminals, `ps`/`lsof` probes, and
the background service the Desktop app starts. The recorder is `crates/tamma-core/src/act_own.rs`.
Call sites never record by hand; the shared helpers do:

- `tamma_core::process::Cmd` is `std::process::Command` with one difference: `spawn`, `output`,
  `status`, their `_retrying` forms, `exec` and `spawn_std` (for a process group or `pre_exec`)
  each record the act before the program starts (`exec` also waits for it to reach the store,
  since it never returns). Production code has no other way to start a program: clippy's
  `disallowed-types` (`clippy.toml`) refuses `std::process::Command` everywhere but
  `process.rs`, `spawn_retry.rs` and test code. It resolves types, so an alias or a renamed
  import is caught too. `open::that`, `open::with`, `open::that_detached` and `open::with_detached`
  are refused the same way (clippy's `disallowed-methods`; the Desktop app opens links through
  `external::open_recorded`, which records the act and then calls `open::that_detached`, or on
  macOS hands the link to LaunchServices in-process, so no program has the URL in its
  arguments), and the site lint
  (`crates/tamma-store/tests/act_sites.rs`) still fails on any `Command::new` outside them,
  `tokio::process::Command`'s included.
- The git runner (`tamma_git::Git::cmd`) builds every command on `Cmd`.
- A terminal's PTY records through the same act (`tamma_core::process::started`).

These events carry `actionId`, `level` (the action's level in the shipped matrix, `null` for a
plumbing id), `decision: "auto"`, `decidedBy: "tamma"` and `actor: "tamma"`. They happen outside
any run, so `workflowId`, `turnId` and `toolCallId` are `null`, and they have no tag.

**Stored small.** The stored payload leaves out what a reader can restore
(`act_events::slim`, the same rules as "Defaults are left out" above): every `null` field, `decision: "auto"`, and on Tamma's own types
`decidedBy` and `actor: "tamma"`. A reader takes an absent field as that default (`null`,
`"auto"`, `"tamma"`); the tests read events through `act_events::full`, which fills them back.
An event stored before slimming, with every field written out, reads the same. A stored
`git status` is `{"actionId":"git.read","level":1,"program":"git","subcommand":"status","argc":2,"cwd":"~/p"}`.
The helpers live in `tamma-core`, so every act family can store the same envelope shape.

### `ACT.PROCESS.STARTED`

| field | meaning |
|---|---|
| `program` | The program's bare name (`/usr/bin/git` → `git`, `git.exe` → `git`), at most 200 characters, with a network host shown as `[HOST]`. A name shaped like a credential (a known token shape, or a long run of mixed letters and digits) is `[REDACTED]`. Behind a sandbox runner it is the program the sandbox runs, not the runner. |
| `subcommand` | From a closed set per program: git's own subcommands (after `-c`, `-C`, `--config-env` and the other global options), and a fixed list for `cargo`, `npm`/`pnpm`/`yarn`/`bun`, `go`, `docker`, `kubectl`, `gh`, `pip`/`uv`/`poetry`, `brew`/`apt`. Anything else is `null`: a host (`ssh prod-db`), a target (`curl localhost`) or text (`echo …`) never becomes a subcommand. |
| `argc` | How many arguments it got. The arguments themselves are never recorded: they can carry a prompt, a commit message, a script or a token. |
| `cwd` | The folder it ran in, shown as paths are (home as `~`, other absolute paths redacted), at most 200 characters, or `null`. |

The action id: a git run's own (`status`/`diff`/`log`/… → `git.read`, `commit` →
`git.commit`, `worktree add` → `worktree.create`, `push` → `git.push`, `fetch` → `git.fetch`, …;
the map is `git_action` in `crates/tamma-core/src/process.rs`). Flags match by prefix, by git's
own abbreviations, down to one letter (`--del` is `--delete`, `--m` is `--mirror`, `--h` is
`--hard`; an abbreviation git would find ambiguous takes the riskier reading), and in clusters.
An option that would lower the id (`rm --cached`, `branch --list`, `config --get`) counts only
written in full. Every force-push form (`--force-with-lease=…`, `-fu`, `+ref`) is `git.push.force.own`,
and every push that can delete a remote ref (`:ref`, `-d`, `--mirror`, `--prune`) is
`git.branch.delete.remote`. `config --unset` and the other config writes are config writes;
`checkout .`, `checkout -f` and `switch --discard-changes` are `git.restore.file`;
`reflog expire`, `gc --prune` and history rewrites are `fs.delete.repo_data`; `rm` is
`fs.delete`; `branch -df` and `symbolic-ref -d` are `git.branch.delete.local.unmerged`;
`checkout <commit> <path>` and `checkout -f -b` are `git.restore.file`. Moving HEAD to an
existing branch or commit (`switch <ref>`, `switch --detach <commit>`, `checkout -` with no
path, `checkout --detach <commit>`) is `git.switch.ref` (level 20); `-b`/`-c` are
`git.branch.create`. A one-word `checkout <word>` is `git.restore.file`: the word may be a ref or
a path, and nothing on disk tells them apart (a tracked file deleted from the folder is restored).
So is `-m`/`--merge` on `checkout` or `switch` (local edits merged into the files) and
`switch --orphan` (every tracked file leaves the work tree). `switch -C`/`--force-create` is
`git.reset.hard`;
`update-ref` on anything but Tamma's own refs (`refs/tamma/…`) is `git.reset.hard`, or
`git.branch.delete.local.unmerged` with `-d`; a forced `fetch` (`--force`, or a `+src:dst`
refspec into anything but `refs/remotes/`) is `git.reset.hard`. A form the map doesn't know is
`shell.run.local` or higher, never a lower-risk id: an unknown subcommand maps to it, and an
option outside the known list (display and selection options, and the ones the map reads) lifts
any id below 40 to it. So does anything that can make git run a program: a global option before
the subcommand other than a folder (`-C`, `--git-dir`, `--work-tree`) or no pager, a `-c`
setting that isn't known (a fixed list of keys, each with the values it may take: an "off"
value counts only for the key it turns off, so `core.fsmonitor=false` is known and
`core.pager=false` is not; filter drivers turned off; the runner's `core.pager=cat`; and
`core.hooksPath` only at this platform's null device (`/dev/null` on Unix, `NUL` on Windows)
or at an absolute path ending in `.no-hooks` or `.no-hooks/none`, Tamma's own empty hooks
folders; a relative one resolves inside the checkout, which can ship hooks there), `-u`, `-c` and `--template=<folder>`
on `clone`, `fetch`, `pull`, `ls-remote`, `init`, `submodule` and `lfs`, and
`submodule foreach`. Every argument is read, past a `--` too: a `--` may be an option's value
(`commit -m -- --amend`), so the riskier reading wins.
A test reads every id from the source and checks it against the matrix, another that every id
below level 40 is in the list the floor lifts (`LOW_GIT_IDS`), and the site lint checks
every `act_as` id. Otherwise the id is the one the call site names (`model.turn` for an agent
CLI, `test.run` for a project check, `preview.run`, `deps.install`, `human.channel` for a
terminal the person opens, `shell.run.elevated` for the CLI install's administrator prompt,
`shell.run.sandboxed` for a sandboxed run); `sudo`, `su`, `doas`, `pkexec`, `runas`, `gsudo` (in any
case, `Sudo.Exe` included) and an AppleScript run "with administrator privileges" are `shell.run.elevated`; else `shell.run.local`.

The act is recorded before the program runs, so a program that hangs or is killed is still
recorded; its exit is an outcome, not an act, and stays with the caller's own events.

### `ACT.ACTS.DROPPED`

No dropped act is silent. An act recorded while no sink is installed, refused by a full queue,
or in a batch the store failed to append (or the sink panicked on) is counted, and the first
batch the store takes after that starts with one `ACT.ACTS.DROPPED` event (`plumbing.events`):

| field | meaning |
|---|---|
| `count` | Acts dropped since the last such event. |
| `noSink` | Recorded with no sink installed (before the daemon opened its store), or queued when the sink went away. |
| `queueFull` | Refused by a full queue. |
| `sinkFailed` | In a batch the store failed to append, or the sink panicked on. |

### How own acts reach the store, and what bounds them

- **Never blocking.** `act_own::record` puts the event on a bounded queue (8192) and returns. One
  writer thread appends queued events to the event store in batches (one transaction each). On a
  full queue an act at or above level 40 waits up to 100 ms for room, once per burst: after one
  wait in vain the next urgent acts don't wait until the queue takes an event again, so a burst
  never stalls its caller for longer. Whatever the queue can't take is counted
  (`ACT.ACTS.DROPPED`). `flush` never blocks either: past its 10-second limit it gives up and
  reports what is still queued. A sink that panics is caught and counted, and the writer
  carries on.
- **No recursion.** The sink (the store's append) runs only on the writer thread, and `record`
  on that thread returns at once. So the event store's own write path (its SQLite writes, its
  blob files) never records an act, and recording can never feed itself.
- **Coalescing is opt-in and fails closed.** Only an act whose action id has a known level of at
  most 3 (`git.read`, `git.fetch`, `fs.read`, `forge.read`, `model.turn`), or that its site
  marks as foldable (`Cmd::foldable`: probes, a run's repeated project checks, `git add`), is
  ever folded. Every other act, and every act whose id has no
  level (`human.channel`), is its own event. A foldable act has a key: program, subcommand,
  action id and folder, so a storm in one checkout never hides acts in another. A key passes 10 events one by one per 10-minute window. Past that, the
  window's acts are folded into one event (the latest one, with `coalesced: n`) written when the
  window ends, and the storm goes on in a window twice as long with no new burst, up to 24 hours.
  A quiet window ends the storm. At most 4096 keys are tracked; acts on a new key past that are
  recorded one by one.
- **Nothing waits in memory at shutdown.** `act_own::flush` and closing the sink write out every
  coalesced count still waiting for its window to end. The daemon closes the sink before the
  store shuts down, on a late failed start too (`cleanup_failed_start`); a start that fails
  before anything else opened drops it, which does the same. If the writer doesn't
  finish within 10 seconds, the daemon logs how many queued events were lost.
- **Marked sites** (`Cmd::foldable`, folded whatever their level): a run's project checks
  (`test.run`, `tamma-workflows/src/ports.rs`), `git add` (in `process.rs`), the run-ports `lsof`/`ps` snapshots,
  the daemon's memory samples (`ps`/`tasklist`, `telemetry.rs`), the peer checks on each
  native-host connection (`ps`/`lsof`, `ipc/native.rs`), the Desktop app's service check
  (`daemon_service.rs`) and the terminal process table (`tamma-pty/src/process.rs`). The checkout
  reads after each agent tool call (`git status`, `git for-each-ref`, …, `observe.rs`) fold as
  `git.read`.
- **Size.** Every field is capped (names and folders at 200 characters, subcommands from a closed
  set). A benchmark-like run (400 git reads, 20 adds and commits, 30 test runs, 10 installs, 50
  helpers over 30 minutes) writes 150 events of about 130 bytes of type and payload, about
  19 KB, plus the store's row for each (about 130 bytes). `a_benchmark_like_run_stays_within_its_byte_budget`
  in `act_own.rs` fails when type and payload grow past 21 KiB.
- **Where no store is.** In a process without the event store (the Desktop app, the `tamma` CLI,
  the `tamma mcp` server it runs for agents, and the sandbox probe), `record` counts the act as
  dropped and records nothing: those sites go through `Cmd`, but their acts don't reach store A
  until those processes forward them to the daemon (a later change). [ACT-SITES.md](ACT-SITES.md)
  counts them separately.

### Remembered approval decisions

A project remembers an answer to a tool approval when the person picks "Always allow / Always
refuse this in this project", or when the Orchestrator decides one
(`tamma_decide::approval_memory`, the `approval_memory` table in the workflow database). These
are governance events, written to the workflow outbox:

| type | fields |
|---|---|
| `APPROVAL.MEMORY.REMEMBERED` | `project_id`, `entry_id` (`am-<n>`), `decision` (`allow`, `deny`), `source` (`person`, `orchestrator`), `action_id` |
| `APPROVAL.MEMORY.REMOVED` | `project_id`, `entry_id`, `reason`: `removed` (the person removed it in Settings) or `replaced` (a newer decision for the same shape) |

**Order and delay.** The gate (`LiveTurn::approval`) works in four stages:

1. **The rules.** The gate classifies the action. Whatever the rules settle, a known action within the dial or a refusal, is answered at once, with no model call.
2. **The Orchestrator's rule-bound cases** ([AGENT-ASKS.md](AGENT-ASKS.md)). For an ask, it answers a read-only step's below-dial ask itself, with no model call.
3. **Memory.** An ask the Orchestrator passes to the person is answered from memory when an entry covers it, still with no model call. Memory is consulted only when the turn has one, and only then does the card offer "Always".
4. **The person.** Only a request that is still an ask goes to the fast-decisions model, which can only tighten it, and then to the person.

Memory answers only an ask the rules escalated for being above the dial (or a read-only step's out-of-scope command that the Orchestrator passes on). It never answers:

- a guard that needs the person;
- level 101;
- an unknown or `ACTION.MISSING` action, or an opaque part (each opaque part is at level 101);
- a request outside the project;
- a request that reaches a host;
- an option the shape can't read;
- a part with a variable or wrapper in front of the program (`FOO=1 ls`, `timeout 5 ls`);
- a part no command-map entry reads (a `map.*` reason);
- an argument that stands for many files or a place the shape doesn't show: a wildcard or brace group (`*`, `a{1..9}`), `.`, any path through `..` (`../package.json`), a git magic pathspec (`:/`, `:(top)`), `~` or a `$` variable, or a folder on disk (`rm -r src`). The value of a `--name=value` option counts as an argument;
- inline code for an interpreter (`python3 -c`, `node -e` or `-p`, `perl -e`), or code piped to its stdin (`echo … | python3 -`, `… | node`): the command map's `*.eval` and `*.stdin` forms.

The key holds the action's level, each part's level, and the working folder relative to the run's folder, so an action whose level rises, or `npm test` run in `sub/`, no longer matches an entry made before.

Every automated answer's `DECISION.AUDIT.MADE` carries `delayMs`, the time from the request reaching the gate to the decision. A per-turn read-only summary carries its slowest `delayMs`. An answer over the 10 ms budget (`AUTO_APPROVAL_BUDGET_MS`) also carries `delayReason: "slow_auto_approval"`. A person's answer carries neither field.

A held tool call (one outside the step's allowlist) records its rules decision time as `decisionMs` on its `DECISION.AUDIT.MADE`; an automated answer's `delayMs` is the same value. The rules have a 100 ms target, measured from gate entry. It is a measurement, never a switch: a decision over it keeps its outcome, its audit carries `overTarget: true`, and a `DECISION.TARGET.MISSED` WARN event (`step`, `toolCall`, `actionKey`, `outcome`, `decisionMs`, `targetMs`) is written with it.

A held call the rules allow (under the dial, remembered, or a managed rule) is answered before its record is written. The record is appended to a journal under the workflows folder before the answer, with no fsync, and a writer commits `DECISION.AUDIT.MADE` after it. On the next start, any journaled record that was not committed is rebuilt from the journal, with its decider and reason. Only a machine crash or power loss before that commit can lose the record; the call itself was allowed. A refusal and a question for the person are written durably before they are returned.

When a held decision cannot be saved (the writer's commit, or a refusal's or ask's own commit, fails with an error), Tamma stops approving held calls by itself: a later call the rules would allow is asked of the person instead, written durably before it waits, with `askReason: "storage_trouble"` on its rules audit. A call with no run inbox to ask in is refused. The Orchestrator's chat gets one `ORC.MESSAGE.APPENDED` note (`kind: "approvals.storage_failed"`) per run. Storage has recovered at the writer's next successful commit: a retry of the failed record, or a probe write when none is waiting, every 250 ms. Automatic approvals then resume, and each noted run gets `kind: "approvals.storage_recovered"`. That note stays owed until it is stored: a run is dropped from the noted set only once its recovered note is written.

A record the writer still cannot write after 20 attempts (about 5 s at 250 ms) is parked: appended to `held-decisions.parked` beside the journal, with an fsync, and taken off the queue. It is logged at ERROR with its decision key, and its run gets one `ORC.MESSAGE.APPENDED` note (`kind: "approvals.record_parked"`) naming the tool call, action key and decision key. A parked record is never queued again, also not at the next start. After a park, only a separate probe write ends the trouble; the parked record stays reported. Every denial (a refusal, a cancellation, an expiry while waiting, a run no longer active) writes its terminal `refuse` or `expired` row before it is answered; a decided row is never overwritten. At start, journal lines that cannot be read (a cut-off append) are dropped with a WARN that counts them, and an append that fails part-way is cut back to the length it had before.

The shape and the request id stay in the table. They never go into the events. A tool call that
a remembered entry answered still records its `DECISION.AUDIT.MADE`, with reason code
`remembered_decision`, `remembered: {entryId, decision, source}`, and `askReason`: why the gate
would have asked had memory not answered (`dial`, `read_only_step`, …). The answer that created an
entry carries `rememberedAs: "<entry id>"`. Clients can't submit `APPROVAL.MEMORY.*` events.
`tamma watch-commands` lists the commands that can never be remembered (unknown, opaque or
unmapped parts), by shape and count.

## Size

Store A keeps act events forever, so each one is bounded, and the bounds are checked when it is
written (`sanitize`), not only by the recorder:

| bound | value |
|---|---|
| command line | 300 characters, after redaction |
| a name, path or ref | 200 characters |
| any string | 300 characters, else the field is dropped |
| a list (paths, commits, servers, names) | 50 items and 2 KB; `more` counts the rest |
| one event's payload | 4 KB as JSON; the largest optional field goes first |
| tags | one (`threadId`) |
| checkout reads | 400 per turn; each git command bounded in time and output |

- 2 events per tool call (its changed files ride on the completion), plus one event per git act it caused.
- No payload field holds content, so no event grows with a tool's output.
- Read-only tools trigger no checkout read.
- Configuration is stored by hash, not repeated each turn.

**Budget test.** `a_turn_stays_within_its_store_budget_and_repeats_no_configuration`
(`crates/tamma-providers/tests/act_events.rs`) records a realistic turn twice in one thread: 20 tool
calls (reads, searches, edits, shell commands and a commit) with the provider's MCP and plugin
inventory. It measures each event's stored size (row, payload and tags), and asserts that the 20
calls' tool events stay under 20 × 1,400 bytes and all of the turn's act events under
20 × 1,400 + 9,000 bytes. It also asserts that the second turn repeats no
configuration. `a_changed_configuration_is_stored_again` checks that a change is written.

Act events are not in the Desktop's projected types or the Activity feed's allowlist yet, so
neither the feed nor chat shows them. They're for history and for #525's own-events tool. A reader
of a thread's own events should exclude `PROVIDER_RUN.TURN.STREAMED` by default (it's stream
plumbing; its `tool_call_*` chunks are superseded by `ACT.TOOL.*`).

## Nothing goes unrecorded: the gaps

Every act lands in store A, and its content belongs in store B. What has nowhere to be recorded
today:

- **Content, until store B exists.** Output, inline code, heredoc bodies, messages and prompts
  are shown as `<arg>`, left out, or kept only in `PROVIDER_RUN.TURN.STREAMED` (tool output,
  `turn_finished`). Store B (#525) is where they go.
- **Arguments and option values** are `<arg>` in store A unless a named position shows them
  (default deny). Store B keeps the full command.
- **What a harness doesn't report** (see the provider table below): hooks, MCP lifecycle for most
  providers, skills used.
- **What git doesn't record** and **what the sandbox doesn't report**: see the two sections at
  the end.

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
  shows its restored files (`changed`, or `ACT.FILES.CHANGED` at the turn's end).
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
  A worktree checkout the Storage page removes is `ACT.STORAGE.CLEARED`.

## Sandbox: what can't be detected

A denied operation inside the OS sandbox (a blocked write, network connection or exec) shows only
in the command's own output, which is content. No backend reports denials to Tamma as structured
data, so act events don't name them. The command's `exitCode` and `status: error` are the record.
