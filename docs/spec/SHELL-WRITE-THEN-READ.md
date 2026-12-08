# Shell write-then-read (S1 / H17)

**Code:** `crates/tamma-decide/src/matrix/matcher.rs`, the S1 loop in the Bash classifier.
**Tests:** `crates/tamma-decide/tests/run_private_temp.rs`,
`crates/tamma-providers/tests/run_private_temp.rs`, `crates/tamma-providers/tests/shell_read_chains.rs`,
`crates/tamma-sandbox/tests/macos.rs`, `crates/tamma-sandbox/tests/linux.rs`.

A shell line can change files and then read them in the same line. The change may have put a
link where the read looks, so the read may follow it to a file the agent may not read. The rule
below keeps a person in the loop for that.

## Owner's rule: no floor inside the verified sandbox

**Ruling:** the owner's, gridcalc v0.1.54 (19 asks, 57 clicks). The write-then-read floor stays
only where there is no OS sandbox. When the sandbox is verified for the command
(`sandbox_verified`, below) on macOS or Linux, no part of the line is floored for an earlier
change or code run: `cat > "$TMPDIR/x.mjs" <<'EOF' … EOF; node "$TMPDIR/x.mjs"` and `python3 - <<'EOF'
(edit a test) EOF; npm test` run within the dial. The sandbox already keeps every read, through
any link a part made, inside the run's read roots, and sandboxed code (`node -e`, 40) could
read any file there itself, so the floor added nothing. What asks on its own still asks there
(`ln -s .env x`, `cat .env`, a write outside the run, `fs.read.outside`).

Without a verified sandbox, and on every other platform, the rule below holds unchanged, and
the sections on the sandbox describe the exceptions that applied before this ruling (they still
decide the audit's reason, `map.s1_sandbox_unverified`, when the sandbox is not verified).

A `cd` after a change also no longer falls back to `shell.run` inside the verified sandbox.

## The rule

After a part of the line changes files or git state, every later part that names a file floors
at `shell.run` (85). That is above the default dial (75), so the line asks.

These later parts are exempt:
- A part that reads no file (`| tail -5`, `echo done`): there is no path for a link to redirect.
- A trailing `git commit …` and verified `git push <remote> tamma/…`, when every earlier change
  was `git add` or `git commit`.

These changes don't count as changes for the rule:
- A write or delete inside the run's own folder (`fs.write`, `fs.delete`,
  `fs.delete.untracked`, `git.commit` at run scope, not elevated), unless the part makes a link or
  moves files (`ln`, `mv`, `git mv`).

Running code counts as a change: a script, a build, or the confirmed check after a write in the
run (it runs what was just written). After it, a part that names a file is floored even inside
the verified sandbox.

## Inside the verified sandbox: the confirmed check's redirect

**Ruling:** accepted with conditions, PR #579. This is the supervisor's call, not the owner's.

When all of these hold, the confirmed check also does not count as a change:
- The part is the confirmed check (`test.run`, the project's test or lint command).
- It does not run what the line writes. A check after a write in the run counts as running
  code (above). Nothing else in the line changes files or git state or runs code, before or
  after the check: in a loop, in the background (`&`) or across a pipe, a part after the check
  in the text can run before it (`while …; do npm test > "$TMPDIR/o"; printf x > package.json;
  done`, `…; node gen.js`, `cd . > package.json`). With any of those in the line, the read
  after the check keeps the floor, with reason `map.s1_write_then_read`.
- Every output redirect of that part writes inside the private scratch folder Tamma made for
  this run (the sandbox's `$TMPDIR`, or its literal path), with links followed. The run folder
  itself is not enough: in a loop or in the background the check can run what it wrote
  (`while true; do npm test > index.js; cat index.js; done`), and a link left in scratch can
  point at such a file. A target with more than one name (a hard link) is not scratch either:
  following links does not reveal it. `/dev/null`, `/dev/stdout` and `/dev/stderr` are fine. Scratch never
  means:
  - a shared temp folder (`/tmp`, `/var/tmp`, the person's own `TMPDIR`), even where the
    sandbox mounts the scratch folder on `/tmp`;
  - another run's scratch folder;
  - a `TMPDIR` the command sets itself (`TMPDIR=/tmp npm test > "$TMPDIR/x"`,
    `export TMPDIR=…`, `env TMPDIR=…`).

  Including scratch is the supervisor's ruling, with this condition.
- Every input redirect is `/dev/null` or `/dev/stdin`.
- The sandbox is verified for this command (`sandbox_verified`):
  - the turn's policy passed its check (`verify_turn`);
  - the agent's binary ran its commands through the wrapper;
  - no confinement failure has latched;
  - the command did not ask for extra network or permission grants (`additionalPermissions`, `networkApprovalContext`); Tamma strips `dangerouslyDisableSandbox` before execution, so that flag does not turn the sandbox off.

  When the command runs, the wrapper repeats the self-test and spawns it through the probe. The
  probe checks its own confinement before the command starts. A failure refuses the command and
  latches the turn unverified.
- The platform is macOS or Linux, where the confinement below is proven. Elsewhere (Windows) the
  floor stays, verified or not.

So `npm test > "$TMPDIR/out.txt" 2>&1; grep -c ok "$TMPDIR/out.txt"` runs.

The check's own redirect into scratch is not "a write in the run" either: no check runs a file
of scratch. So the same check repeated, in a loop or in the background, each into scratch, reads
as the one check does (`for i in 1 2; do npm test > "$TMPDIR/o$i" 2>&1 & done; wait; grep -c ok
"$TMPDIR"/o*`, roombook v0.1.51).

**Without a verified sandbox** the floor stays, and the line asks. When the check's redirect was
the only change before the floored read, the audit's `<script>` part says why: reason
`map.s1_sandbox_unverified`, raised by `no_sandbox`. Every other floor keeps
`map.s1_write_then_read`.

**Why the sandbox matters.** Inside it, the check can write only in the run's folders and cannot
reach the network. Reads are limited to the read roots, and a link resolves to its target before
the check. So a link the check makes, or one already in the run, cannot lead the read after it to
a file outside the run or to a secret outside it. The sandbox still lets the run read its own
secret files (`.env*`); closing that is the follow-up PR #585.

**Proof.** `tamma-sandbox`, `a_script_written_into_the_run_reads_nothing_outside_even_through_links`
(`tests/macos.rs`, and `tests/linux.rs` at both levels; CI requires both levels). The confined
command:
1. writes a script into the run;
2. links to a file outside the run, a secret, and the outside folder;
3. runs the script.

The script reads each one directly and through the links, plus a link placed before the command.
The OS denies every read, and the script's own read of a file in the run succeeds.

**Still floored with the sandbox on:**
- other code before the read (`node scripts/x.mjs > "$TMPDIR/x"; grep … "$TMPDIR/x"`);
- the check writing outside the run, or to the shared `/tmp` even when the private `/tmp` is
  mounted (`npm test > /tmp/x`);
- the check after a write in the run (`sed -i …; npm test > "$TMPDIR/x"; grep …`): it runs what
  was just written;
- any other change or code run in the line, after the check too (`npm test > "$TMPDIR/o" &
  printf x > package.json; wait; cat "$TMPDIR/o"`, `…; node gen.js`);
- the check writing into the run folder rather than scratch (`npm test > index.js`);
- a part with a file redirect of its own, after code ran.

## Other rules that lean on the verified sandbox (gridcalc v0.1.54)

- **`kill` stops only what the command started, on macOS.** Seatbelt allows `signal` only to
  `(target same-sandbox)` (`tamma-sandbox` `macos.rs`). With the sandbox verified, `kill` with any
  operand (`kill $P` after `P=$!`, `kill "$(cat "$TMPDIR/server.pid")"`, a signal option) is
  `process.stop.own` (25), form `kill.same_sandbox`, guard `requires_signal_confined`. On Linux
  (Landlock scopes signals only from ABI 6) and without a verified sandbox it stays
  `process.kill.other` (85). `pkill -P <pid>` (a process's children, `kill $SPID; pkill -P
  $SPID`) is the same `process.stop.own` (form `pkill.children_same_sandbox`); `pkill` by name
  and `killall` always stay `process.kill.other`.
- **`tar -x` into scratch.** `git archive <run commit> | tar -x -C "$TMPDIR/base"` is not raised
  as an archive extraction when the sandbox is verified on macOS or Linux and the one `-C`
  (`--directory`) resolves inside the run's scratch folder. A second `-C`, a clustered `-xC`, or a
  folder anywhere else keeps the raise.
- **A loopback request to the line's own server.** A port is classed `run`
  (`local_service::ports_the_line_serves`, `tamma_decide::matrix::ports_served_in_background`)
  only when all of these hold; this does not need the sandbox:
  - the same command starts a server on it in the background (`&`), unconditionally (not after
    `&&`, `||` or `|`, not inside `if`/`while`/`for`/`case` or a function), before its first
    `curl`/`wget`: `PORT=3917 node src/server.js &`, `PORT=3187 npm start &`;
  - the runner is `node`, `npm`/`pnpm`/`yarn` (`start`, `run`, `dev`, `serve`, `preview`), `npx`,
    `bun`, `deno` or `python`, with a script and no info or inline-code option (`--version`,
    `-e`, `-c`, `-m`, `--check`, …), and a literal numeric `PORT` of 1024 or more;
  - nothing listens on the port when the command is decided: the listener snapshot (which on
    macOS cannot see other users' sockets) and a live bind of `0.0.0.0` and `[::]` without
    address reuse both find it free;
  - it is not a Tamma, control or risky port.
  A request to a port no server in the line starts (gridcalc v0.1.54 ask 25, `curl
  localhost:3187` alone) still asks.

## Shell shapes the reader reads (gridcalc v0.1.54 full run, asks 20-69)

- **`2>` to a file** is a write like `>`: the redirect's own rules judge where it goes
  (`node src/server.js > "$D/srv.out" 2> "$D/srv.err" &` writes scratch; `2> ~/.zshrc` asks).
- **`printf` after a literal format** prints data: `printf '%s' "$d"` with `d=$(…)` is a read.
  `printf -v NAME` and an unknown format still ask.
- **A loop's values inside double quotes** next to an unknown one are written back with `\"`,
  `\$`, `\\` and `` \` ``, each one literal character (`echo "$n $t  $s"` over
  `'data-testid="sort-asc"'` or `'$A$1'`). Any other backslash, backquote or `$(` there is still
  unread shell.
- **A loop's glob with `-` inside it** (`for f in .run-output/*-test-output.txt`) keeps naming
  files; one that starts with `-` stays dynamic.
- **A loop past 256 parts** (ask 42: 43 strings, six commands each) is read once ahead and
  then once with its value unknown, as a list longer than 64 words is; whatever its body writes
  is still judged. The flattened command may be 64 KB (known values such as `$TMPDIR` spelled
  out in every pass); the typed command keeps its 16 KB cap.
- **An unquoted heredoc that expands only plain parameters** (`cat > "$T/probe.mjs" <<EOF` with
  `'$W/src/ops.js'` in it) is data written to its target, like a quoted one. `$(…)`, backquotes,
  `$[…]` and `${…}` operators keep it code. The governance check reads its body as data; and a
  word that is a path segment (`grep -v 'config/git'`) is not an argument to `tamma`.
- **New read forms:** `cmp`, `git check-ignore`, `git for-each-ref`, `grep -f <file>`, `git show`
  of several `<rev>:<path>` blobs, and `--no-ext-diff`/`--no-textconv` on `git log`; `curl
  --path-as-is` on a local request.

What still asks from that run: a request to a port no server in the line started (ask 25);
`cd "$OLDPWD"` as the first command (ask 38: the folder the previous command left is not known);
`git config --list --show-origin` (ask 57: every setting on the computer, credentials included);
reads of Tamma's checkpoint commits by short id, `$(git rev-parse <short>)`, `git ls-tree <rev>`
and `git grep <rev>` (asks 50-56, 62: #315 admits only the run's own commits as full ids). Ask
58 (`git show` of the base's blobs without `--no-textconv`) goes to the Orchestrator, not the
person.

## PR #625 review hardening

- **`perl -0`** takes its octal digits as one option (`-0777`, `-00`): `-0pi` is the in-place
  form; `-0pi123`, `-08pi` and any in-place suffix are not, and an in-place edit of a file outside
  the checkout asks.
- **Process substitution** reads as the name `/dev/fd/tamma-process-pipe`, never a real path; a
  line that spells that name, `/dev/fd/N` or `/proc/self/fd/N` itself is read as written.
- **`cd` with `CDPATH`** set (inherited or assigned) leaves the folder unknown; `cd -` after
  `OLDPWD` changes is unknown too.
- **`.git` in any spelling** (`.GIT`, `.g?t`, `[.]git`, `\.git`, braces) counts as the git folder.
- **`tar -x -C`** into scratch counts only when the folder, links followed, is inside scratch.
- **A read-only step's own answer** (`read_only_step`) never covers a project write: `perl -i` on
  a project file, or a `curl`/`wget` that saves outside scratch or sends data, goes to its rules.
- **A tracked listing** (`$(git ls-files)`) stands for the index of the asked folder only when
  no part of the line may change the index, the files or the programs: not before it, and not
  after it either (a part put in the background with `&` or joined by `|` runs while the listing
  does: `cat $(git ls-files) & git add .env`). No `cd`, `pushd` or `popd` may come before it
  (`cd /other/repo && cat $(git ls-files)` lists another checkout). A program that may change
  files may rewrite `.git/index` too, so the shell reader drops the listing after one.
- **A name built from a value** (`"$D/index"`, `` `p`/x ``) or quoted apart (`?""g?t`,
  `"."g'i't`) may be `.git`. Only `$TMPDIR` (the run's scratch folder) and a whole
  `$(git ls-files)` are known not to be; a `$` in single quotes or that starts nothing
  (`grep -E 'js$'`) is no expansion.
- **Each tracked listing counts as one target** toward the judge's target limit, however many
  files it names.

### Review round 2

- **`printf`** reads its operands as data only after a format typed whole whose `%` directives
  print text: `%%`, and `%s`, `%b`, `%q`, `%c` with plain flags and a typed width or
  precision. zsh reads the operand of a number directive (`%d`, `%x`, `%f`, …), a `*` width and
  `%(…)T` as arithmetic, which runs `$(…)` in a subscript
  (`X='x[$(id)]'; printf '%d' "$X"`); a format built from a value (`printf "a$FMT" "$X"`), or
  with a positional `%1$s`, may be any of them. These ask as any program given an unknown value.
- **`grep -f`** in any spelling reads its pattern file: attached (`-f.env`) or at the end of a
  cluster (`-vf .env`). Of `e` and `f` in a cluster, the first takes the rest as its value.
- **A quoted redirection target starting with `&`** (`> "&pwn"`) is a file of that name;
  `2>&1` is still a duplication.
- **`case` patterns**: a pattern's `)` closes no group when reading which servers a line starts,
  so a server in a `case` branch stays conditional.
- **`pkill -P`** keeps its sandbox exemption only when no value in it stands outside quotes
  (an unquoted unknown value may split into `-F file` or `-l`); a `$!` the line set is a number.

### Review round 3

- **`printf`** is a read only with a text format, whatever its operands: zsh evaluates a number
  directive's operand and assigns through `%n` even when the operand is typed
  (`printf '%d' 'psvar[$(id)]'`, `printf '%n' PATH`). A format with a glob outside quotes
  (`printf a* x`) or that starts with `-` is not a text format either. Each asks.
- **A tracked listing** after a folder change asks however the `cd` is wrapped (`builtin cd`,
  `command cd`, `time cd`, `! cd`). A part beside the listing is read with its unknown values
  as they are (`cat $(git ls-files) & sort $(cat args)` may be `sort -o file`), and what runs
  beside it is looked for inside command, process and heredoc substitutions too
  (`echo $(cat $(git ls-files) & git add .env)`, `cat <(…) >(git add .env)`).
- **`.git` through an expansion** is read with the quotes of the whole part, across `/` and `=`
  (`touch "a/'$D/index"` expands `$D`); `$(git ls-files)` is known only as a whole component.
- **The floor's flat reading** writes a process substitution's pipe as `/dev/null`: on Linux
  `/dev/fd` is a link to `/proc/self/fd`, so the pipe's name read as a path went through `/proc`
  and asked (`diff <(cat a) <(cat b)`). A descriptor path the line spells (`/dev/fd/63`,
  `/proc/self/fd/63`) still asks.

### Review round 4

- **A `printf` format the shell expands** is no text format: a `{` or `~` outside quotes, or a
  `=` starting the word (`printf ~+ x` is `$PWD`, which may hold `%d`; `printf {-v,PATH} …`
  is `printf -v PATH …`). Quoted, braces are text (`printf '{"type":"module"}'`).
- **A tracked listing** beside a `printf` that does not only print (`printf -v PATH …`,
  `%n`, `%d`, a format built from a value) is unknown: such a `printf` may change files and
  redefine programs as far as the listing is concerned.
