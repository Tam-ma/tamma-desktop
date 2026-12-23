---
schema: 1
kind: pr
pr: 1119
title: config.prompts lists prompts without their text, in pages; config.prompt sends one
date: 2026-12-23
agent: claude
---

## What happened
The release-gate live smoke (#1115) found Settings › Prompts empty on every platform. `config.prompts` sent each prompt's text twice (`body`, `builtin_body`); with the live store's 403 prompts the reply was about 2.5 MB, and the router refuses any reply over the 1 MiB frame (FrameTooLarge). The list now carries no text (digest and size instead) and comes in pages of at most a quarter frame (`after` / `next_after`); the new `config.prompt` sends one prompt's text for the editor and refuses one too large to send by name (`PROMPT.TOO_LARGE`). Set and reset answer with the list entry.

## What we learned
A list reply whose size grows with the store's content fails only when the live store grows: fixtures with a dozen short prompts never come near the frame. Any list over store or user data needs a bound by construction (no text, plus pages), and a test with thousands of entries through the real router. A single text can pass the frame too: JSON escaping makes a 256 KiB prompt of control characters about 1.5 MB.

## Keep doing
Put a store-sized fixture through the real router for every IPC list, and assert counts and ids only, never prompt text.
