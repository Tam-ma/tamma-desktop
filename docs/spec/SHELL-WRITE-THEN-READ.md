# Shell write-then-read (S1 / H17)

**Code:** `crates/tamma-decide/src/matrix/matcher.rs`, the S1 loop in the Bash classifier.
**Tests:** `crates/tamma-decide/tests/run_private_temp.rs`,
`crates/tamma-providers/tests/run_private_temp.rs`, `crates/tamma-providers/tests/shell_read_chains.rs`.

A shell line can change files and then read them in the same line. The change may have put a
link where the read looks, so the read may follow it to a file the agent may not read. The rule
below keeps a person in the loop for that.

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

**Pending the owner's ruling (PR #579).** If the ruling is no, this exception is removed.

When the line runs inside the verified sandbox (`sandbox_verified`), the confirmed check
(`test.run`, the project's test or lint command) also does not count as a change, as long as its
own redirects stay inside the run:
- every output redirect writes inside the run folder or its temp folder (`$TMPDIR`, or `/tmp` when
  the private `/tmp` is mounted); `/dev/null`, `/dev/stdout` and `/dev/stderr` are fine;
- every input redirect is `/dev/null` or `/dev/stdin`.

So `npm test > "$TMPDIR/out.txt" 2>&1; grep -c ok "$TMPDIR/out.txt"` runs. Without the sandbox
it asks, as before.

**Why the sandbox matters.** Inside it, the check can write only in the run's folders and cannot
reach the network. A link it makes can only point at what the sandbox lets the run read, so the
read after it cannot reach a secret outside the run.

**Still floored with the sandbox on:**
- other code before the read (`node scripts/x.mjs > "$TMPDIR/x"; grep … "$TMPDIR/x"`);
- the check writing outside the run (`npm test > /tmp/x` without the private `/tmp`);
- the check after a write in the run (`sed -i …; npm test > "$TMPDIR/x"; grep …`): it runs what
  was just written;
- a part with a file redirect of its own, after code ran.
