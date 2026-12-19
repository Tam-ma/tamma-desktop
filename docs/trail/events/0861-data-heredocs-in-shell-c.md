---
schema: 1
kind: pr
pr: 861
title: Strip data heredocs inside bare shell -c wrappers
date: 2026-12-18
session: aad12354-27ed-49d2-94ab-340fc5655ecf
agent: claude-code
---

## What happened

A coding agent such as Codex, running in a worktree inside Tamma's state root and writing files with heredocs wrapped in `/bin/zsh -lc "..."`, had the command refused as `governance.change` (level 101, `OpenedPath`). `shell_without_data_heredocs` only inspected top-level heredoc tokens, so `shell_reach` treated the `-lc` script as an unfollowed shell invocation and ran `path_tokens` over the heredoc data bodies. Relative strings such as `'../src/app.js'` resolved against the worktree cwd into the enclosing state root. The same gap let the loose governance word scans in `is_governance_command` (shared by approvals and `tamma-shell-reader`) read data bodies inside `-lc`. `normalize::without_data_heredocs` in `tamma-decide` now strips `cat` and `tee` data heredocs inside a single bare POSIX `-c` or `-lc` wrapper: it unwraps when no code heredoc remains and re-wraps in the original shell prefix when one does (such as `python3 - <<'PY'`). 6 commits, 6 files.

## What we learned

- The security cases stay refused: `echo hi > ../escape.txt`, `cat ../../secret`, `cp x ../y`, `cat > ../escape.txt <<'EOF'` and `bash -c '...' _ ../secret` still hit the state-root fence, interpreter heredocs are unchanged, and `tamma dial 100` inside a data heredoc body stays `governance.change` at level 101. Test these before and after, not just the false refusal.
- Review found that stripping heredoc bodies can hide a secret read, so the plain `$VAR` and `${VAR}` expansions in unquoted heredocs (`<<EOF`, `<<-EOF`) are tracked and checked with `reads_secret_env`, while quoted delimiters (`<<'EOF'`, `<<"EOF"`, `<<\EOF`) stay pure data. A credential name must match exactly (`$NAME_SUFFIX` is not `NAME`), and `$$NAME` is the process id followed by literal text.
- Native `Bash` and `shell` argv arrays are normalized into one quoted command string up front, and empty or malformed arrays fail closed as `shell.opaque`, so an array command never classifies as an empty read. Trailing positional operands of `-c` are kept, and only the script operand is replaced.
- On macOS, `Command::spawn` with `current_dir` set uses non-atomic `pipe()` plus `fcntl(FD_CLOEXEC)` and falls back to `fork()` plus `exec()`. A concurrent fork could inherit a new stdout pipe's write end, which held the pipe open and turned a `NoReport` into a 15-second `Timeout` in the sandbox tests. Serializing spawns with `SPAWN_LOCK`, scoped to `Command::spawn()` only, fixed it. A second kill after the child was reaped was dropped, because a reaped PID can be reused.
- On Windows the tool name `shell` is a non-POSIX shell that skips heredoc stripping, so the test uses `Bash` there.
