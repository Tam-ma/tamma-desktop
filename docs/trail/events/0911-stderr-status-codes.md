---
schema: 1
kind: pr
pr: 911
title: A 429 or 529 on stderr is a rate limit only as an HTTP status
date: 2026-12-19
session: c5276f80-3672-4f15-b8a5-c80cdffd68b7
agent: claude-code
---

## What happened

Before this change, `classify_plain` read any `429` or `529` in a CLI's stderr
as a rate limit, including timings, ports, ids and line numbers. That marked a
provider rate-limited and failed over to another provider. `rate_limit_status`
now accepts the number only in a status shape. The review took three rounds.

- Round 1 (0a284693c): the first narrowing lost real shapes such as key names
  (`statusCode`, `status_code`), a trailing `.` or `:`, "Server returned 429",
  "[429]" and a bare status line. It also still read counts after a status word
  ("Error: 429 tests passed"), exit codes and file names as statuses.
- Round 2 (062958dea): this round added line-leading `429 Client Error`,
  `429 status code (no body)`, `429 {`/`529 <`, "Failed to fetch: 429",
  "status was", `api` and `upstream`, plus more counts and "exited with code".
- Round 3: three of round 2's alternatives were too broad.
  - `: 429` at the end of any line made "Total: 429", "PID: 429",
    "Processed items: 429" and "Lines changed: 529" read as rate limits. That
    branch now needs a failed fetch or request before the number: "failed to
    fetch" or "request failed", then `:` or ` - `.
  - A line-leading `429 {` or `529 <` also matched numbered listings
    (`   429\t{`, `529 <div>`). It now needs exactly one space and a JSON
    object (`{"`) or an HTML opener (`<!doctype`, `<html`, ...).
  - `api` and `upstream` were read as status words, so "api: 429 requests
    served" and "API 429 calls today" were statuses. After those two words the
    number must now end its line or its clause.

## What we learned

A pattern written from one example ("Failed to fetch: 429") generalizes to its
loosest reading (any `: 429` line). Each new alternative needs a negative that
shares its shape but means something else, written before the alternative.

Real wordings, taken from installed packages rather than guessed:
- The Stainless SDKs (openai-node, anthropic-sdk, cloudflare) build
  `${status} ${msg}`, with the raw body when it is not JSON, and
  `${status} status code (no body)` when there is no body.
- wrangler prints `Failed to fetch repository catalog: ${status}` and
  `HTTP error: ${status}`.
- `@cloudflare/workers-utils` prints `Failed to fetch ${resource} - ${status}`.
- miniflare prints `request failed: ${status} ${statusText}`.
- undici's `throwOnError` prints `Response status code ${statusCode}`.
- `fetch` itself never throws on an HTTP status: "fetch failed" and "Failed to
  fetch" with no number are network errors.

## Keep doing

Find a wording's source in the real package (`grep` the npx cache) and cite it
next to its test. Collect a per-line before/after verdict with a throwaway
probe test, because a list-driven assert stops at its first failure.
