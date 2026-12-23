# Agent asks: the Orchestrator routes, the person answers in the main chat

An agent never asks the person directly. When a tool call needs an answer (the autonomy rules
escalated it instead of running or refusing it), the ask goes to the Orchestrator. The Orchestrator
decides, bound by rules, whether it answers itself or needs the person. When the person is needed,
the card is in the **main chat**, not in the agent's thread. The agent's turn waits on the
Orchestrator either way.

Code: `crates/tamma-providers/src/orchestrator_route.rs` (`route`), called from
`LiveTurn::approval` in `crates/tamma-providers/src/turns.rs`. Types (`Routing`, `RouteRule`,
`RouteKind`, `RouteTo`, `AskedBy`, `OrchestratorAnswer`) are in `crates/tamma-decide/src/decision/mod.rs`.

## The rules

`route` checks these in order. The first that applies decides.

| order | rule (`routing.rule`) | when | who answers |
|---|---|---|---|
| 0 | `agent_question` | the agent asks the person a question (`agent.ask.person`: AskUserQuestion), whatever its level | the person, with no judge (`routing.kind: agent_question`) |
| 0a | `guard_needs_person` | a shell call that changes the user or the privileges anywhere in it (`sudo`, `sudoedit`, `doas`, `su`, `pkexec`, `runas`, `run0`, `gosu`, `su-exec`, `setpriv`, `chroot`, `nsenter`, `unshare`, `capsh`, AppleScript's `with administrator privileges`, PowerShell's `Start-Process -Verb RunAs`): alone, by path, in any case, behind a wrapper (`xargs sudo`, `env -i sudo`), in a script (`bash -c 'sudo …'`, `eval sudo …`), in a function, or after a command the engine could not read | the person, at every dial, with no model call |
| 1 | `unclear` | the guard is `unknown_action` (a tool the harness does not have); or a shell command the engine could not take apart or reduce (`actionId: "unknown"` as seq 902 was, or `shell.opaque`: `eval`, `xargs`, `sh` of a file the line wrote, `bash -c "$X"`; level 101) and every part it did read is within the dial; or `action_missing` (a program the command map does not know) and every other shell part is within the dial | the Orchestrator's model maps it, the engine decides, else the person; a known escalation inside it (below) goes to the person as `always_ask` with no model call |
| 2 | `always_ask` | a known action at level 101, or the guard is `always_human`, or `action_missing` beside a part above the dial | the person |
| 3 | `unclear` | above the dial with the guard `exceeds_dial`, and only parts the rules could not read reach that level: a file the line writes and then reads or runs (`raised_by: write_then_read`), or a structural disqualifier (`reason: map.structural_disqualifier`, such as `cat $(ls src)`, placed at `fs.read.outside`) | as rule 1 |
| 3a | `host_process_list` | above the dial with the guard `exceeds_dial`, and every part above the dial is `ps` reading outside the run (`fs.read.outside`, 90), with no extra grant or changed check | the Orchestrator refuses it by rule, with no model call; never the person |
| 4 | `above_dial` | any other ask above the dial | the person |
| 5 | `read_only_step` | at or below the dial, the guard is `out_of_scope` only because the step is read-only (`ReadPolicy::read_only_step_answer`) | the Orchestrator |
| 5a | `guard_triage` | at or below the dial, the guard is `out_of_scope` and only a soft scope guard holds the call (`ReadPolicy::soft_scope_guard`): a path or folder outside the checkout, no checkout, git reaching past the run, an ambiguous backslash path, a non-POSIX shell, or a read-only step's guard rule 5 could not answer | the Orchestrator's model refuses it with guidance, or passes it to the person (`guard_needs_person`); it is never offered an allow |
| 6 | `guard_needs_person` | any other guard at or below the dial (a changed project check, a policy that names the person, extra grants, a protected dependency, the access floor, the spend limit): policy and hard guards | the person |

Rule 3a is the supervisor's ruling on host-wide `ps`: it stays at `fs.read.outside` (90), but it
never reaches the person. The sandbox (Seatbelt) blocks `/bin/ps` anyway, so an allow would only
fail. The Orchestrator refuses it (`routing.answer: host_process_list`, `decider: orchestrator`,
`outcome: refuse`, `choice: deny`, `escalate: false`), and the agent is told: "the Orchestrator
refused it: a list of every process on the machine is outside this step's sandbox, and the sandbox
blocks ps. To see whether your server is up, check your server by requesting its port, e.g. curl
localhost:<port>, or use the pid your own command started". Rules 0a and 2 come first, so `sudo
ps aux` and `ps aux; cat ~/.ssh/id_rsa` still go to the person; so does `ps` beside another part
above the dial (`ps aux && cat /etc/hosts`: `above_dial`).

Rule 5a is the owner's rule that agents ask the Orchestrator, and only the Orchestrator decides a
person is needed (supervisor's ruling on Addition 1). The guard partition is
`AskReason::is_soft_scope_guard`, an exhaustive match: `outside_checkout`, `no_checkout`,
`git_outside_run`, `shell_outside_checkout`, `non_posix_shell` and `read_only_step` are soft;
`tool_input_unseen` (a tool that hides its input forces a person), `access_floor`, `spend_over_limit`, `extra_permissions`,
`check_changed`, `protected_dependency`, `dial`, `always_asks`, `write_then_read`,
`unknown_tool` and `action_missing` are not. The engine names a scope guard before a forced
person, so a soft guard is triaged only when nothing else holds the call too: no extra grant, no
changed check, no forced person (a managed rule, a protected dependency), no always-ask or
unknown action, no action or part above the dial, and no entry beside it that asks (the access
floor, the spend limit). The triage runs on the unclear asks' channel (below): its own
`orc-judge-<uuid>` key, the deadline, the cap on running judges, the call fenced as untrusted
data, a secret or hidden characters withheld; a judge's own turn is never triaged. The model may
reply only `{"decision":"deny","guidance":"…"}` or `{"decision":"escalate","reason":"…"}`; there
is no allow. A deny refuses the call (`routing.rule: guard_triage`, `routing.answer:
guard_triaged`, `routing.judge.outcome: denied`, `decider: orchestrator`, `outcome: refuse`,
`choice: deny`, `escalate: false`), and the agent gets "the Orchestrator refused it: the act is
outside what this step may touch." followed by the model's guidance. The guidance is checked
whole, never cut or cleaned: one line, at most 400 characters, no control or direction
characters, nothing redaction would change. It goes to the agent only; the audit keeps the
engine's words. Anything else (escalate, another decision such as an injected `allow`, an extra
field, a guidance that fails the check, no judge, a timeout, a failed turn, a busy judge, an
input too large or withheld) goes to the person as `guard_needs_person`, with `routing.judge`
saying how the triage went. Its delay is the model path's: it is in `routing.judge.delayMs`
only, never a top-level `delayMs` or `slow_auto_approval`. The worst a misled model can do is refuse a call the person might
have allowed.

Rule 0 is the agent's own question (tabby 104). It is level 101 so that no dial answers it for
the person, but it is not a risk the rules can weigh. The supervisor's ruling on #587: it is its
own kind, `agent_question`, neither `unclear` (only an ask the model was asked is unclear) nor
`always_ask`. The owner's words for where it goes: "agent asks the orch and orch decides it needs a
person or not, in main chat not agent chat". Until that path lands it is shown to the person,
recorded as `routing.kind: agent_question` with the person answering.

Rule 0a is the supervisor's ruling on #587: every program whose job is to change the user or the
privileges asks at every dial, with no model call, recorded as `guard_needs_person`. The rules
hold such a call as `shell.run.elevated` (101, locked: no override lowers it) whatever command it
carries, so the highest dial asks too; a command under it that is 101 already may keep its own id.
The router then names the guard. Both read the call's words as a shell reads them (quotes and
backslashes joined away: `s""udo`, `s\udo`; or a backslash as a Windows folder separator), by
program name (`/usr/bin/sudo`, `C:\Windows\System32\runas.exe`), in any case (`SUDO`: a macOS
volume is case-insensitive). A word that only contains one (`pseudo`) is not one. Only a shell call
is read so; another tool's text holds no commands. This replaces the action map's "Decision 1"
(a recognised command under `sudo` kept its own level, so a dial of 95 or more ran `sudo ls`). That
decision was not labelled an owner answer, and the write-up it came from (`action-levels-v2.md`)
is not in the repo; the supervisor's ruling stands unless the owner made that call.

A ruled ask nobody answers, or that ends unanswered (`approval_timeout`, `turn_cancelled`,
`channel_closed`), ends with an audit of its own. It carries the ask's routing, its rule and
kind, as the person's answer does (shepherd's call), without `routing.judge`.

Every ask records why it asked: exactly one of a `routing.kind` (`always_ask`, `unclear`,
`unseeable_value`, `agent_question`) or its rule (`above_dial`, `guard_needs_person`,
`read_only_step`, `host_process_list`, `guard_triage`), never both and never neither (shepherd's condition; the owner's rule "record
every approval and why it asked"). `unclear` is recorded only for an ask the model was asked
(supervisor's ruling); one that holds a value nobody can see is `unseeable_value` instead, and one
it never was for any other reason (no judge attached, as many judge turns running as allowed, an
input too large or withheld) is `always_ask` (owner's ruling: 0 model calls is always-ask).

Rule 5 answers by rule. The Orchestrator:

- **allows** a write inside the run's temp folder (`scratch_write`: a file tool's write there, or
  a shell line that only writes there and runs nothing), or a command that runs something and
  changes nothing outside it (`local_run`). A temp folder inside the run folder is project files,
  not the temp folder;
- **refuses** a change to project files (`project_write`). The agent gets the reason "this step is
  read-only and may not change project files. Write scratch files under $TMPDIR instead, or leave
  the change to the implement step", and the turn continues.

Remembered decisions are not consulted yet. When they are, they come after the guard rules: a
remembered decision may answer an ask above the dial, but never an always-ask action or an ask
the rules could not read (`unclear`).

Every rule but `unclear` and `guard_triage` is a clear case: the decision engine settles it, with
no model call, within the 100 ms budget. Rule 6 used to be called `unclear` (pending the model);
it is policy and hard guards (a changed project check, a policy that names the person, extra
grants), which the model never sees, so it is `guard_needs_person` again. The unclear asks the
model maps are rules 1 and 3; see below. The soft scope guards it triages are rule 5a.

## No delay under the threshold

Under automation the accepted delay for an approval is 100 ms, and once an action is known to be
under the threshold nothing may delay it (owner, 2026-12-06). Taking the model off that path, as
below, is the supervisor's option-A ruling on #578, not the owner's. So:

1. The decision engine classifies the action.
2. A known action under the dial that the rules allow runs at once. So does an ask the
   Orchestrator answers itself (rule 3). Both are decided by the rules alone, synchronously on
   the turn's approval path. No model is asked: neither the fast-decisions point (P4) nor its
   acting decider. Nothing waits on the Orchestrator's session, another turn or another open
   ask. The dispatch recheck below is a local path check, inside the same budget.
3. The model may still review what the rules do not allow (above the dial). An unclear ask
   (rules 1 and 3) goes to the Orchestrator's model, below.

Every automatic answer of the rules or the Orchestrator's rules carries `delayMs`: the time from
the request reaching the turn to the answer. An answer of the Orchestrator's model carries its own
delay in `routing.judge.delayMs` instead, and is not held to the 100 ms budget. The read-only summary carries the slowest of the calls it batches. A delay over
100 ms is logged, and `workflow.timing` counts it per phase as `slow_auto_approvals`, a defect.
#552's request and answer events are to carry the same delay, with a `slow_auto_approval`
reason, once it lands.

On a read-only step, a pinned project check may run only while the checkout is clean at its
pinned commit. Checking that starts `git` four times. v0.1.46 checked it at every place one
approval needed the turn's test commands, in the approval event and again in the decision: 44
`git` processes for one Bash approval, about a second on a busy machine (g46). Now each approval
checks once and keeps the answer until it is decided, so it starts `git` at most four times. It
checks again within the approval after a tool call that may write started or ended alongside it,
and keeps nothing while one runs; a read (`Read`, `Grep`, `Glob` ...) changes nothing. The next
approval checks again, so an edit made between two approvals is seen, whoever made it.

## Checked again at dispatch

The Orchestrator's allow is checked again when the tool call is dispatched, as the rules' own
allow is. If the answer no longer holds (a scratch file became a link out of the run), the ask is routed again and
the new decision recorded: a refusal, or a card to the person.

## Unclear asks: the Orchestrator's model maps them, the engine decides

The owner's ruling: "no you should involve llm when its not clear". An ask is unclear when the rules
escalated it because they could not read the act, not by policy (rules 1 and 3). Policy is never
unclear and never reaches the model: a managed refusal (never an ask), Codex's ask to run without
its sandbox (`shell.run.unsandboxed`, 101; Claude's `dangerouslyDisableSandbox` is stripped before
it runs, #601), a known level-101 action, an always-ask rule, a part whose own action is above the
dial, and an ask that is also out of scope. Because the engine decides a call it cannot read before
its other guards, those guards are checked again before the judge (`ReadPolicy::held_beyond_reading`):
extra network or permission grants, a changed project check, a call out of scope (no
checkout, a folder outside it, a protected dependency), and an entry beside the unread action
that asks (an environment floor, the spend limit, a refused or out-of-scope target, which the
audit drops behind its unread action) send an unclear call to the person (`guard_needs_person`).
The floor's "paths Tamma cannot resolve" is the call being unread, not a guard, when the
command being unread is all it asks about: each path the list names is classed against the
floor. So the floor is read again as if a verified sandbox contained the call. A command floor
it names then (`kubectl patch $(ls src)`, which the unresolved paths hid), or a reach it still
cannot resolve (`/proc`, another user's home, a search with no folder, no state root, the
transcripts), sends the call to the person. A refused floor is in the rules' own decision (an
opaque read of an agent's transcripts is `always_ask`), and a command the engine reads in an
unclear call is classed with its floor (`printf x | xargs grep kubectl README`: `always_ask`). A structural disqualifier the
engine raised for a known escalation (`sudo`, `doas`, `nice sudo`: `shell.run.elevated`, 101; a
remote host, a protected path, a secret) is policy too: only a disqualifier nothing raised
(`nohup`) is unclear.

The supervisor's ruling on #587: the model never grants anything on its own authority. It only
says what the action IS, and the engine decides by levels.

The supervisor's ruling on opaque values (it replaces anything earlier that conflicts):

- **Order.** #585's literal evaluation of `$(echo …)`/`$(printf …)` runs first, then #584's reader
  marks what is still unknown, then the judge. Merge order: #584, #585, #587.
- **Level.** `shell.opaque` and `unknown` stay at 101: the dial can never allow them on their own.
  A lower level would let a high dial run an unread command with no judge at all.
- **Route by kind, not by level** (`routing.kind`): a known always-ask action goes to the person
  with no judge (`always_ask`); `shell.opaque`, `unknown` and an unknown tool go to the judge, and
  the engine decides on its list by levels (`unclear`); a value nobody can see before it runs
  (`bash -c $X`) goes to the person with no model call (`unseeable_value`). The dial and scope
  rules (`above_dial`, `guard_needs_person`, `read_only_step`) carry no kind: their `rule` says why.
- **What #584 names, it routes.** `shell.invalid` (no shell accepts it) and `shell.oversize` (past
  what one decision reads, 16 KiB of parts among its limits) are locked at 101: the person answers
  as `always_ask`, and the model is never shown them. A known escalation is looked for in each
  command the split cuts out (quotes dropped; a redirection's `&`, as in `2>&1`, `<&0` or
  `&>out`, is not a separator, and the redirection is read as written). A piece of the shell's
  grammar is `shell.invalid` alone and is passed over, since the reader's parts for the whole
  call hold its commands: a bare `fi`, `done` or `esac`, or a `for`, `select` or `case` header
  with no `do` in it, in a call with no backquote. A block's end with anything after it
  (`fi > /etc/passwd`) and a header with its body (`for y do ssh host ls`) are not passed over. Any other command that is
  `shell.invalid` alone (`ssh host 'echo >'`, read without its quotes) holds the call for the
  person as `always_ask`. A construct #584 reads into a part of its own leaves `shell.opaque`: `xargs cat` is
  `cat` of paths Tamma cannot resolve (90), so outside a verified sandbox the floor's entry for
  those paths (101) is the rules' action and the person answers; in a sandboxed turn it is
  above the dial only through its unread part, and the judge maps it.

Code: `crates/tamma-providers/src/orchestrator_judge.rs`, attached by the daemon as
`ChatJudge` over `HubChat` (`crates/tamma-workflows/src/ports.rs`).

- **Its own turn key.** Each judge turn runs on a fresh key, `orc-judge-<uuid>`, like the help
  replies' `orc-help-…`. Never the Orchestrator's chat `orc-<project>`: a turn there would make the
  chat "in flight", and a switch of its provider or model is refused while a turn is live. The
  supervisor's rulings: "all sub agents of orch should be run on sub threads that dont block orch's
  provider or model switch", and "any side quest that the orch need to do is a bg thread".
  An ask from a turn on a judge key never calls the judge again: the person answers it.
- **A background thread.** The judge runs on its own thread. Only the asking agent's turn waits,
  for at most the deadline (`JUDGE_DEADLINE`, 20 s). Every other turn and the chat go on. At the
  deadline, or when the asking turn ends, the judge turn is cancelled by its key. At most four
  judge turns run at once (`MAX_RUNNING_JUDGES`); past that the person answers (`busy`), and a
  place is given back when its turn ends. A judge turn the asking turn gave up on before it
  started does not run on: the port registers the key's drive first, then checks whether the
  asking turn stopped waiting, so the cancel reaches either the check or the turn.
- **A known escalation is not asked about.** In a shell call the engine could not read whole,
  the router classes each command between shell separators (`;`, `|`, `&`, parentheses, braces,
  new lines), with leading `if`/`then`/`do`/... and quotes taken off, and again with each wrapper
  in front of it taken off: an assignment prefix, `env` (`-i`, `-u NAME`, `-C dir`, `--`),
  `command`, `exec` (`-a name`), `nohup`, `setsid`, `nice` (`-n N`, `-N`), `ionice` (`-c`, `-n`),
  `timeout` (its flags and duration), `flock` (its flags, lock file, `-c`), `xargs` (its flags and
  their values), `eval`, and `bash`/`sh`/`zsh`/`dash`/`ksh -c`. One the rules read themselves above
  the dial (`ssh host ls` inside a `case`, behind `env` or `xargs`): the person, recorded
  `always_ask` (supervisor's ruling: an ask the engine escalated with no model call is
  always-ask), and the model is not asked. A wrapper whose program cannot be told (a flag the
  router does not know, `env -S`'s split string) is `unseeable_value`, with no model call.
- **Data, not instructions.** The prompt fences the tool call, and the parts the rules could not
  read, as `<tool_call untrusted="true">`, with tag delimiters escaped. The model must judge
  exactly what runs, so nothing is cut, masked or stripped: an input over 16 KiB (`too_large`), or
  one holding a secret or control or direction characters (`withheld`), is not judged, and the
  person answers. In a read-only step the prompt says the step may not change project files.
- **An action list, not a verdict.** The prompt numbers the parts the rules could not read (or
  the whole call, when they read none of it) and gives the action map's ids. The reply must be
  exactly `{"parts":[{"part":1,"actions":[{"action":"<id>","paths":[…],"hosts":[…]}]}]}`, or
  `{"cannot_map":"…"}` (optionally in one code fence). Anything else is `unreadable`, an
  `{"verdict":"allow"}` included.
- **The engine decides.** The list must map every numbered part once, name only ids the action
  map has, and name every path, dotted file name and host in the call (`unmapped`
  otherwise). A host is a URL's host, a numeric address as `inet_aton`
  reads one (`127.0.0.1`, `127.1`, `0x7f.0.0.1`, `0177.0x1`, `0x7f000001`, and a lone decimal
  from eight digits, `2130706433`), `localhost`, `host:port`, or an scp-style `[user@]host:path`
  or `user@host`, a host alias with no dot included (a host, never a project file; the path after
  the colon must be named too). Any other word with a colon (an IPv6 address, `a/b:c`) the engine cannot place. A path
  glued to one short flag letter (`-o/etc/x`, `-I./inc`) is the path it names, and a word glued to
  it (`-obuild`) is placed as any word; a cluster with a path or file name later in it
  (`-xo/etc/x`, `-xonotes.md`) the engine cannot place. A bare word (`build`) must be named when the
  project has a file or folder by that name. A name with a trailing dot (`example.com.`,
  `localhost.`) is the host without it; a single word with one (`done.`) is a bare word, as
  without it. A write or delete must name a path or host, and a network action (the `net` app's,
  or any the map places remote: `web.fetch`, `browser.open.public`) must name a host: with none
  there is nothing to class (a read-only step's scope included), so it is `unmapped`. The engine then classes each named action at its own level, and each path and host
  as it would any call: a path under a delete as `rm`, under a write as `Write`, otherwise as
  `Read`; a host as a fetch. A call whose words the engine cannot place is `unseeable_value` without asking the model, since the model could not map a value it cannot see: a `$X`/`${X}` expansion, a substitution the engine cannot bound (below), a backslash or a quote inside a word, an assignment to any variable outside a small inert set
(`CI`, `DEBUG`, `FORCE_COLOR`, `LANG`, `LC_ALL`, `NO_COLOR`, `NODE_ENV`, `RUST_BACKTRACE`, `RUST_LOG`,
`TERM`, `TZ`), quoted, appended (`PATH+=…`), indexed (`a[0]=…`) or through `env` (`LD_PRELOAD=…`,
`PATH=…` change what runs) or in a tool input's environment object (any key naming one, such
as `"env": {"LD_PRELOAD": …}`), or a change of folder (`cd`, `pushd`, `popd`, `-C dir`, `--chdir`, `--directory`, `--work-tree`, `--git-dir`). So is a named path starting with `~` or stepping up with `..`.
- **A substitution only when bounded** (supervisor's ruling on #587). A `$(…)` or backtick
  substitution may reach the model only when its inner command is one simple command (no `;`,
  `&&`, pipe or redirect) that lists names (`ls`, `find`, `fd` as `fs.read`; `git ls-files` as
  `git.read`), the engine classes it as that one read inside the project within the dial and
  runs it, its output is not run (as the program, `./$(ls)`, or after assignments or a keyword,
  `CI=1 $(ls)`, `if $(ls)`), not given to a runner (`eval`, `sh -c`, `xargs`, `source`) or an
  interpreter (`python3`, `node`, `perl`, `ruby`, `php`, `lua`, `awk`, `osascript`), and the
  model maps the outer action to a project glob
  the engine checks (`fs.read src/**` for `cat $(ls src)`). A path the model gives as the
  call's own `$(git ls-files)`, as written, stands for the files that listing names, read from
  the index as the shell reader expands it (#584), and bounds it without a glob; every other
  listing still needs one (gridcalc v0.1.54 ask 1, which the judge escalated for want of a
  glob). The listing stands for the index only when nothing earlier in the line may change the
  index, the files or the programs (`git add -A && wc -l $(git ls-files)` does not), and the
  files it names do not count toward the 64-target limit. A file's content (`$(cat list)`) is
  any text and is never bounded. A redirection anywhere in the command (`<f $(ls)`, which may
  stand before the program), `coproc`, `time` (`time -p`) and a versioned interpreter
  (`python3.12`, `lua5.4`, `node22`) count as running the output too. A program's name is
  matched without case, as a case-insensitive disk finds it (`Python3`, `/usr/bin/SH`). A glob is classed as the rules class a `Glob` call on its fixed
  folder (`src`), which scans it for secrets and links out, and by what the links under it lead
  to as deep as the glob reaches (a `*` its own level, `**` up to 16): a link out of the project
  (`src/linkfile` to `/etc/hosts`) is classed where it leads, so the glob is not a project read.
  A link that leads nowhere, a folder of more than 10,000 entries, or a `**` glob deeper than 16
  levels refuses the glob; a glob that writes or deletes is never mapped. "Inside the project"
  with no glob is unbounded. An inner command that is not such a read, a nested or unclosed
  substitution: `unseeable_value`, with no model call. `$((…))` arithmetic holding only digits
  and operators is not a substitution; anything else in it (a backtick, a variable index) is.
- **Words the shell expands are unseeable.** A shell word with a brace (`.{env,txt}`), a bracket
  class, an extended glob (`@(…)`) or a wildcard names files the shell picks, which the list
  cannot name word for word: `unseeable_value`. So is a call run from another folder (`cwd`,
  `directory`, `workingDirectory`, `workdir` naming anything but the project).
- **The list's verb never lowers a target.** Every path the list names is also classed as a
  write to it (a file in it, for a folder) in an editing step, so a protected path
  (`.claude/settings.json`, `.git/hooks`) asks whatever verb the model named. So is a dotted
  name the list gives only as a host (`opencode.json`), and every file and folder under a
  glob's fixed folder at any depth, since a folder the glob matches can be written into (`*`
  matches `sub`, which holds `sub/opencode.json`); a glob whose fixed path is a file
  (`sub/opencode.json/*`) is classed as a write to that file. A glob reaching more than 1,000,
  whose fixed folder lies out of the project (a read root, or a link to one), or with a link out
  of the project anywhere under its folder (the walk stops there, so what lies after it is never
  checked), is refused, and one whose folder does not exist yet asks, as the rules cannot
  resolve it. A host is classed
  as a command reaching it (`curl -q`, so the person's `.curlrc` plays no part), as a send when
  the action writes or deletes remotely, so a metadata, local or LAN address asks. A port the
  call names is the host's, with a path, query or fragment after it or not
  (`127.0.0.1:4321/api`): the list must name `127.0.0.1:4321`, and the rules class the host at
  that port (Tamma's own service, a control port such as Docker's or DevTools', always asks). An
  action that runs a program, or writes Tamma's own records (`doc.accept.*`), in a read-only
  step, or a paid action (`process.long`, `agent.delegate`) past the spend limit, goes to the
  person.
- **The engine's literal evaluation comes first.** A literal the engine reads itself
  (`eval '…'`, `bash -c '…'`) is decided by the rules and never reaches the judge. #585 adds
  literal `printf`/`echo` and pure filters to that evaluation, so the six `$(printf …)` replay
  asks (609, 623, 654, 692, 809, 863) become known words before any judge call. Every one within the dial and allowed in the step: it runs
  (`allowed`). Any action above the dial or always-ask, or any target the rules would not run
  (outside the project, a secret, a write in a read-only step): the person (`escalated`). So text
  in the command (an injected allow, or a list) cannot widen anything past what the engine
  classifies. A `cannot_map`, a failed turn, no judge attached, or no reply by the deadline: the
  person. The judge never refuses on its own.
- **Never remembered.** A judged decision is not kept: the same call asked again is mapped
  again. The project's remembered answers (#581) are looked up only after the Orchestrator
  passes an ask on, so a judged allow never reaches them, and they keep only asks the rules
  escalated for being above the dial (or a read-only step's out-of-scope command), never an
  unread call the judge maps.

## Reads are level 0

Owner's rule (gridcalc v0.1.54): reading a file in the project, or the project's own git
history, is level 0 and never asked, at any dial. `fs.read` and `git.read` ship at level 0 (an
account override stays at 1 or above); everything that guards a read keeps its own action and
level: secrets (`fs.read.secrets`), a file outside the run (`fs.read.outside`), a recursive walk
over a secret, a dirty index, a patch that would show a secret file.

- Any commit of the run's repository is history it may read, by full or short id, by a ref, or
  as `$(git rev-parse <rev>)`; a name git resolves to no object at all reads nothing. A tree,
  blob or tag id is not a commit, and `git show <rev>:<path>` stays bound to a path that is no
  secret.
- `git ls-tree`, `git check-attr`, and `git grep` at a revision with counts or names only
  (`-c`, `-l`, `-L`, `-q`) are reads; `git grep` printing lines of a revision is not.
- `git config --list` (and `--get <key>`) is a read only where none of the settings git sees
  (system, global, local, worktree, their includes) looks like a credential: no
  `credential.*` key other than a helper named by plain words, no `*.extraheader`, no password
  or token key, no URL with a user or password in it. The caller reads them first.
- A loopback request to a port nothing listens on, checked live, reaches nothing: it runs.

One recorded ask still reaches the person by design: a line that starts with `cd "$OLDPWD"`
(the folder the agent's previous command left, which this line cannot know) and then runs code
it imports from there.

## What is recorded

Every ask the rules escalate gets one `DECISION.AUDIT.MADE` with:

- `routing`: `{ to: "orchestrator" | "person", rule, guard, answer, askedBy: { role, subThreadId, stageId, phase } }`;
- `guard`: the reason code the rules escalated with (`out_of_scope`, `exceeds_dial`, ...). The names
  are the existing `ReasonCode` names, the same ones #552 puts on `DECISION.APPROVAL.REQUESTED`.

When the Orchestrator answers, the same audit also has `decider: "orchestrator"`,
`escalate: false`, `reasonCode: "orchestrator_allowed"` or `"orchestrator_refused"`, the reason
text, and the usual `auditId` (a stable decision id), `actionId`, `level`, `dial` and `shape`.
The tool's `ACT.TOOL.STARTED` / `ACT.TOOL.COMPLETED` say `decidedBy: "orchestrator"` with
`decision: "auto"` (allowed) or `"denied"` (refused). See [ACT-EVENTS.md](ACT-EVENTS.md).

When the engine allows an unclear ask from the model's list, the audit has
`decider: "llm_judged"`, `reasonCode: "llm_judged_allowed"`, a reason naming the model and the
engine's reason (the actions and levels, "each within the dial 75"), `routing.rule: "unclear"`,
`routing.answer: "judged"`, and `routing.judge`: `{ outcome, model, reason, actions, delayMs }`.
`actions` is the model's list as the engine classed it: `{ part, action, level, targets }`, each
target `{ kind: "path" | "host", target, action, level, allowed }`: the path or host as the model
wrote it, with secrets redacted as commands are (the event store is local and records everything
but secrets), beside the engine's classification. `reason` is always the engine's words, never the
model's. Whenever the model was asked, `routing.judge` is there, whatever came of it (`allowed`,
`escalated`, `unmapped`, `unreadable`, `timed_out`, `failed`, `unavailable`, `busy`,
`unseeable_value`, `too_large`, `withheld`, and `denied` for a soft guard's triage, rule 5a), each with the engine's reason, so a card the person answers says why the engine did not clear it. An `unmapped` list is still recorded as the model named it (shepherd's call): each action by its map id (made printable, at 101, when the map lacks it), with the paths and hosts the engine can class. An `unreadable` reply, or one that says the model could not map the call, has no list: `actions` is empty and the reason says so.

When the person answers, the audit keeps the rules' decider and reason code, and `routing.to` is
`person`. The answer's own audit (`decider: "user"`) carries the ask's routing too, so it says why
it was asked (`routing.kind: agent_question` for the agent's question, as #578 writes it), but not
`routing.judge`: the judge's record and its delay stay on the ask, counted once. The pending approval in `provider.turn.events` (`pending_approvals[].routing`) and the
`approval_requested` event carry the same `routing`.

## Where it shows

- **Main chat** (`OrcThread`, marked `data-chat-thread`): the one card with Allow and Deny, a row
  of the thread placed when the agent asked, among the messages. It says which agent and step asked ("@tester asked in the verify step") and why: the kind
  when the ask has one, else the rule. Only `unclear` says that what the model said it does needs
  the person; an ask the model was never asked does not. A change of user or privileges (the
  card's `elevated` mark) says so ("this runs a program as another user or with raised
  privileges, so it always needs you"), though its rule is the guard's (shepherd's call).
- **The agent's thread** (the sub-agent dock): "@tester is waiting on Tamma (Bash)", with a link
  that brings the main chat's card into focus. No buttons.
- **Decisions panel**: lists the same pending asks.

An ask the Orchestrator answered shows no card anywhere.

## A read-only step that changes the run folder

A `local_run` the Orchestrator allows runs code (`node "$TMPDIR/check.mjs"`, `npm run lint`).
Until the sandbox mounts the run folder read-only for read-only steps, that code can still write
inside the run's worktree. This was the supervisor's ruling on #578, not the owner's: keep the
Orchestrator's answer, and record any such change.

Tamma diffs the worktree around every read-only step's turn: research and the other stages of a
workflow that do not implement, and the coding and debugging stages that do not edit (design,
red review, verify, self-review, ...). Code: `crates/tamma-workflows/src/read_only_watch.rs`.
The checkout belongs to the agent, so it is read with `tamma_git::observe::RepoSnapshot`: only
the checkout's own git folders, guarded git (no file-system monitor, filter or hook a step could
have planted), no link followed, no file content read. What counts is what git sees: created,
modified, deleted, renamed or restored tracked and untracked files (by size, modification time
and, on unix, change time and file id, which a program cannot set back), and a moved `HEAD`.
Ignored files (dependencies, build output) and files inside submodules are not compared. If the
checkout's git folders were replaced during the step, that is recorded instead.

A change is recorded as `STEP.WORKTREE.CHANGED`, an event and not an ask:

| field | value |
|---|---|
| `workflowId`, `projectId` | the work run (also tags) |
| `stage` | the step's stage id (`research`, `design`, `verify`, ...) |
| `devRunId` | the coding or debugging run, when the step is one of its stages |
| `readOnly` | `true` |
| `paths` | changed paths relative to the worktree, sorted, at most 20, each secret-redacted and cut to 200 bytes |
| `pathCount` | how many paths changed in all |
| `headMoved` | whether the branch's last commit changed |
| `gitFoldersReplaced` | the checkout's git folders were replaced during the step, so its file changes could not be read |

The coding run's verify and self-review briefs list every change recorded for the work run
("Changes a read-only step made to the run folder"), each path quoted as data, and ask the step to
report each one and say whether it belongs in the work.

## Timing

An Orchestrator answer is a decision, not a person wait. The run timing view counts the model's
allowances apart (`phases[].llm_judged_tool_calls`) and adds up how long asking turns waited on the
model, whatever it answered (`phases[].llm_judge_ms`, from `routing.judge.delayMs`). That is the
LLM path's delay, kept apart from the clear path, which records none. A timing view (#552 / #556) counts a person
wait only when `routing.to` is `person`; #552's `answered_by: "orchestrator"` is the matching value
for the Orchestrator's answers.

## A workflow step never puts itself to sleep

Supervisor's ruling: "in a workflow turn, an agent putting itself to sleep is never right." In a
workflow step's turn (`ReadPolicy::workflow_step`: research, plan, implement, a review, a coding or
debug step, a requirements step, the completion check, a Tamma AI step), a sleep, wake-up or schedule tool
(`schedule.create`: Claude Code's `ScheduleWakeup` and `CronCreate`, Tamma's `tamma_wake_schedule`;
Codex, OpenCode, Pi and ACP have none of their own) is refused by the rules at every dial, even 100
(`ReadPolicy::sleep_refused`). It never reaches `route`: no person card and no model or judge call
(the fast-decisions point is not asked about a call the rules refuse, as it can only tighten). The
agent reads "Do not sleep or schedule a wakeup in a workflow step; run the command in the
foreground and wait on its exit." (`WORKFLOW_SLEEP_REFUSAL`), and the turn goes on.

The audit is the rules': `decider: "rules"`, `outcome: "refuse"`, `escalate: false`,
`actionId: "schedule.create"`, `reasonCode: "policy_disabled"`, with no `routing`;
`ACT.TOOL.STARTED` records `decision: "denied"`. A foreground wait (`sleep 30 && npm test`, a
long test run) is not this rule's: the rules read it as the command it is. Every second of it counts
against the run's time (tool time, or the turn's agent time), and the run timing view drops no
wait inside or between a step's turns. Tamma sets the flag on every step's policy (`Workflows::approval_policy` in
`crates/tamma-workflows/src/engine.rs`, which the stage, completion-check, requirements and
dev-run policies build on), where it starts a step's turn (`run_provider_turn` in
`crates/tamma-workflows/src/ports.rs`, for a requirements or dev-run step with no work run), and
on the Tamma AI step's policy (`crates/tammad/src/brain_exec.rs`); the Orchestrator's chat and a person's own turn leave it off,
and a wake-up there follows the dial (`schedule.create` is 40).

## A workflow step's held command: the person answers in the main chat

A workflow step's ask that the Orchestrator does not allow is refused (`OrchestratorAnswer::StepHeld`,
`STEP_HELD_REFUSAL`), with one exception: a shell command whose answer can be remembered for
exactly that command. That means `ReadPolicy::memory_key` gives it a key, the one key from
`tamma_decide::approval_memory::shape_key`, which pins an unlisted program's whole text and its
folder and refuses pipes, redirects, substitutions, a variable in front and always-ask actions. It
also needs a run whose asks go to the Orchestrator (`mediating_run`, the same gate as every other
held ask) and a turn with a project memory. Such a command is put to the person in the main chat
(`routing.in_main_chat`, `routing.to: "person"`), never with a card in the agent's chat:

- The step's call is parked with no card: `pending_approvals[]` does not list it, and
  `provider.turn.approval.respond` refuses it. The turn's stream gets `approval_held`. The
  project's Tamma gets a `HeldCommandAsk` with the command and folder masked
  (`tamma_core::redact::redact_command`).
- Tamma posts the question in the main chat (`ORC.MESSAGE.APPENDED`, `kind: "step_command"`) and
  wakes the Orchestrator (`run.asks`, held ask kind `step_command`, `orchestrator_may: ["deny"]`).
  Only the person may allow it. The Orchestrator's `workflow.answer` with choice `allow` works only
  with the `person_message_id` of the person's own reply. That reply must be an inbound person
  message, written after the question was shown, that clearly allows or refuses, and is used once.
  A message the Orchestrator wrote, or one relayed from an agent, is refused.
- The deny-only mark: the Orchestrator may refuse the command itself (choice `deny`, without
  `person_message_id`), for example when it is outside what the run should do. The waiting call
  is refused with `MAIN_CHAT_ORCHESTRATOR_REFUSAL` (`HeldCommandAnswer::OrchestratorRefuses`,
  decided by `orchestrator`), and `ORC.STEP_COMMAND.REFUSED` is recorded. Nothing is remembered.
  The question stays with the person: a new try of the same command waits on it again without a
  second question, and the person's later reply is still remembered as theirs. No answer type
  lets the Orchestrator allow a command (`HeldCommandAnswer` has no such case).
- The answer is remembered as the person's decision (`source: person`) for exactly that key, then
  resumes the parked call (`ActiveTurnRegistry::answer_in_main_chat`). Yes runs exactly that
  call. No refuses it (`MAIN_CHAT_REFUSAL`), and the agent goes on: that is not a step failure.
  The next try of the same command is answered from memory at once. Another command asks again.
- The call waits up to `ReadPolicy::held_command_wait` (spec data `held_command_wait_ms`, 1 s to
  1 h, default 1 h). That wait is the person's and is never charged to the step. After it, the
  agent reads `MAIN_CHAT_WAITING` and the question stays open. A later answer is still remembered
  and answers the next try.
- The question is kept in the database. After a restart, the same step asking the same command
  finds it and is bound to it, so it is never asked twice. An answer after the step moved on
  (the run ended or went to another stage) keeps nothing (`ORC.STEP_COMMAND.ANSWERED` is not
  recorded), and the command is asked again if a step needs it.

## For a simulated person (benchmarks)

Watch the main chat's thread (`[data-chat-thread] [data-approval-anchor]`), or `provider.turn.events` →
`pending_approvals[]` with `routing.to == "person"`, and answer with
`provider.turn.approval.respond`. The agent's dock has nothing to click. Below-dial asks from
read-only steps (verify, self-review) no longer reach the person at all.

## Not routed yet

These asks still reach the person without passing through `route`: a provider's own ask-the-person
tool as a question (`AskUserQuestion`, Codex `requestUserInput`; the approval part is routed as
`agent_question`, rule 0), agent help requests, thread and delegation questions, and the requirements, dev-run
and brain respond paths. They are follow-ups.
