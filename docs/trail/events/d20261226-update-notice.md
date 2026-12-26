---
schema: 1
kind: decision
title: Automatic desktop update checks and quiet once-per-version notice
date: 2026-12-26
session: aba2e544-a109-45b0-be9d-26fd0215b270
agent: gemini
---

## What happened
Added startup and daily automatic update checks in Tamma Desktop with a quiet dismissible in-app notice (once per version across restarts) leading to Settings > Updates, plus an on-by-default switch stored in `localStorage` under `tamma.desktop.updates.v1`.

## What we learned
- `tauri-plugin-updater` 2.14.1 applies `UpdaterBuilder::timeout` to both check and download requests, so limiting a stuck check without risking large downloads requires wrapping `updater.check()` with `tokio::time::timeout` instead of `.timeout(...)` on the builder.
- With Tamma's static `latest.json` endpoint (no URL placeholders), `tauri-plugin-updater` 2.14.1 sends `GET` with `Accept: application/json`, `User-Agent: tauri-plugin-updater/2.14.1`, and `Referer` on redirects via `reqwest` defaults, and sends no app version, OS, or CPU arch.
- Sharing `ui.notice` requires the notice callback to report whether the slot was free so an automatic update notice never overwrites another active notice, persisting `announcedVersion` only after it is actually shown and retrying on the next 15-minute wake tick without re-fetching.
- `stage_update` in `updates.rs` must keep already-downloaded bytes when a check returns the same version so a subsequent check never discards a finished download.
