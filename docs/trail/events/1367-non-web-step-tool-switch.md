---
schema: 1
kind: pr
pr: 1367
title: Disable built-in web tools on non-web restricted steps
date: 2026-12-29
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added `allows_web_tools`, `is_builtin_web_tool_name`, `Capabilities::disables_builtin_web_tools`, `TurnRequest::require_builtin_web_disabled`, and `Capabilities::satisfies_request`. Claude Code (`stream_json`) now passes `--disallowedTools WebSearch,WebFetch` on non-web restricted turns and verifies `SessionInventory::builtin_web_tools()` on the `system/init` frame. OpenCode denies `webfetch`, `websearch`, and `codesearch` in `OPENCODE_CONFIG_CONTENT` and `requirePermissionPolicy`. ACP transports without a CLI web-tool switch keep `disables_builtin_web_tools = false` so existing flows (`require_builtin_web_disabled = false`) remain unaffected while strict non-web steps skip them with a capability note.
