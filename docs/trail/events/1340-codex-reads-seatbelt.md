---
schema: 1
kind: pr
pr: 1340
title: Keep macOS Codex Seatbelt read-deny patterns within sandbox-exec limits
date: 2026-12-27
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Codex (`codex-cli 0.180.0`) failed to start on macOS because `codex_reads.rs` emitted two kinds of macOS read-deny globs that `sandbox-exec` rejected: brace-grouped patterns exceeding ~1024 bytes when compiled to Seatbelt regexes (exit 65, `Error reading string`) and negated glob classes `[!...]` (exit 71). `codex_reads.rs` now caps macOS brace-grouped patterns at 280 bytes (`BRACE_PATTERN_MAX_BYTES`) in both `emit_left` and `compact_macos`, replaces negated classes on macOS with compact positive ASCII complement classes (`<= 12` atoms each, excluding both cases of every kept letter and leaving other leading characters for verbatim emission), and adds a real `/usr/bin/sandbox-exec` test (`macos_generated_profile_loads_in_real_sandbox_exec`) verifying profile load, open-path reads, and closed-path denials.

## What we learned
- macOS `sandbox-exec` rejects regex string literals above ~1024 bytes (exit 65) and rejects kernel regex character classes with 16+ atoms (`sandbox_apply: Invalid argument`, exit 71).
- A trailing `-` inside a macOS Seatbelt `[...]` class is misparsed and matches excluded letters; omitting `-` from the positive class and emitting hyphen-prefixed entries verbatim avoids the bug without loosening coverage.
- Codex 0.180.0 compiles macOS read-deny globs case-insensitively, so positive complement classes must exclude both ASCII cases of every kept letter.

## Keep doing
- Test generated macOS Seatbelt profiles directly against `/usr/bin/sandbox-exec` with real open-path and closed-path read checks, not only against regex helpers in unit tests.
