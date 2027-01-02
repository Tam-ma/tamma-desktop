---
schema: 1
kind: pr
pr: 1416
title: Limit sandboxed package installs to approved package sites via per-install proxy (TAM-174)
date: 2027-01-02
session: 3e6c4cba-6667-408a-af46-26936cf6da59
agent: antigravity
---

## What happened
Replaced `.outbound_internet(true)` on sandboxed dependency installs (`crates/tamma-git/src/setup.rs`) with a bounded per-install local filtering proxy (`crates/tamma-git/src/install_proxy.rs`), enforced by macOS Seatbelt (loopback proxy port only) and Linux bubblewrap `Level::Full` (private network namespace with a `net-proxy` TCP-to-Unix bridge in `crates/tamma-sandbox/src/linux/run_net.rs`). Added person-only host storage (`install_proxy_hosts`, workflows schema 26, project or computer scope with `DEFAULT_INSTALL_HOST_SCOPE = Project` and separate `allow_private` opt-in), computer-only Desktop approval card (`GATE_BLOCKED = "deps_install_blocked"`), Settings management UI, quiet Desktop info notice for optional blocked sites on exit 0, and CI coverage (`deps_install_confinement` and `install_proxy_e2e` with `TAMMA_SANDBOX_REQUIRE=full` in `rust-sandbox-linux`).

## What we learned
- Passing a file descriptor backed by `<state_root>/worktrees/setup-logs/<id>.log` directly as `stderr` into macOS Seatbelt causes Node.js (`npm`/`pnpm`/`yarn`) to abort inside `node::InitializeOncePerProcessInternal` because Seatbelt denies `fstat` on FDs backed by hidden `<state_root>` paths. Piping `stderr` (`Stdio::piped()`) and draining it into the setup log alongside `stdout` fixes real sandboxed `npm ci`.
- Redacting `Proxy.auth` in `Proxy`'s `Debug` impl is not enough when `Policy.env` stores proxy URLs containing `user:pass`: `Policy` also needs a manual `Debug` impl that replaces `proxy.auth` in `env` values.
- Live `cargo fetch --locked` into an isolated empty `CARGO_HOME` confirmed that `index.crates.io` and `static.crates.io` alone are enough for Cargo sparse-index fetches, so `crates.io` can stay out of `REGISTRY_HOSTS`.
- Linux `sun_path` has a 108-byte cap, so per-install proxy Unix sockets under `<state_root>/sandbox/` must use a short name (`p-<16-hex>/s`) rather than a long UUID directory name.
- Separating `allow_private` from `user_added` prevents allowing an ordinary public package site from opening RFC1918/LAN via DNS rebinding, while keeping explicit private/internal registries working.
- Advancing `GATE_BLOCKED`'s bookmark `attempt` on revoked `install_proxy_hosts` rows lets Tamma open a fresh approval card when the person later removes a site in Settings, without weakening the one-retry-per-answer cap.
- `tamma-store --test act_sites` scans every new `TcpListener::bind`, `TcpStream::connect`, `UnixListener::bind`, `fs::*`, and `execute_batch` site in production Rust; updating `docs/spec/act-sites.v1.json` with `ACT_SITES_BLESS=1` and regenerating `docs/spec/ACT-SITES.md` via `scripts/act-sites-table.py` keeps the act-sites contract green.

## Keep doing
- Run a live check with real `npm ci` and `cargo fetch --locked` inside the OS sandbox whenever changing install sandboxing or stdio/env wiring—fake script tests alone do not exercise Node.js startup `fstat` checks or live registry redirects.
- Keep `tamma_sandbox::Policy::Debug` and proxy error/log paths covered by credential-redaction tests.

## Open
- Chaining through a company outbound proxy (`HTTPS_PROXY`/`HTTP_PROXY` set on the daemon) is not yet supported by `InstallProxy`; Tamma detects and surfaces this clearly on the blocked-host card and in the setup log.
- `Network::outbound_internet` remains in `tamma-sandbox` for now (unused by any install, enforced by test) and can be removed in a follow-up cleanup.
