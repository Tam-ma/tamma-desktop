# Multi-device sync: your other computers as remotes

**Status:** Proposed design, revised after the owner's answers on #284, including adding projects on other computers. No code yet. Phase 1 starts only after this doc is reviewed and merged.
**Not on the v0.1.26 release path.**

One person uses Tamma Desktop on several computers: Mac and Windows now, phones later. On any of them they should be able to:

- see the same projects, threads, workflow runs, cards and approvals;
- chat, start work, answer cards and approve, wherever the work runs;
- hand a thread off to another computer (a later phase);
- drive another computer's daemon remotely.

The model is T3 Code's environments. Its docs were read for reference only (`remote.md`, `connection-runtime.md`, `environment-auth.md`, `t3-connect.md`, `context-handoffs.md`, `packages/tailscale`). No T3 code is copied. §15 lists what we took and what differs.

## 1. Summary

1. **A project lives on the computer where it was added.** All its work runs there: agents, worktrees, tools, approvals and secrets. That computer is the project's **home**.
2. **Every other paired computer is a full remote client for it.** From a remote, or a phone, you can open the home's threads, chat, start work, answer cards, approve, see diffs and files, and add a new project on that computer. Each command runs on the home and records which computer sent it.
3. **Remotes don't copy data.** Each Desktop's `tammad` holds one live connection per paired computer, plus a short-lived cache for offline display. The home is always the source of truth. Brain runs keep the existing rule: the server wins.
4. **Three transports:**
   - **LAN:** pairing by code, approved on both screens, no seat needed.
   - **Tailscale:** routes detected from `tailscale status`.
   - **The Tamma AI gateway:** the address book, plus an encrypted relay for computers that aren't on the same network.

   Content is end-to-end encrypted on every path. The gateway never sees content, tokens or keys.
5. **Paired computers get full remote use by default.** Each paired computer can be revoked, or switched to read-only. A remote can change a project's settings, which is `operate` and attributed. App-wide settings stay per computer. A remote can never open a terminal, read secrets, or pair and revoke devices.

## 2. The model

```text
        Mac (home of projects P1, P2)                 Windows PC (home of project P3)
 ┌─────────────────────────────────────┐        ┌─────────────────────────────────────┐
 │ Desktop UI ── shows P1 P2 (local)   │        │ Desktop UI ── shows P3 (local)      │
 │            └─ shows P3 (remote) ─┐  │        │            └─ shows P1 P2 (remote)┐ │
 │ tammad: runs P1, P2              │  │        │ tammad: runs P3                   │ │
 │   connection owner → Windows PC ◄┘  │        │   connection owner → Mac ◄────────┘ │
 └──────────────────┬──────────────────┘        └──────────────────┬──────────────────┘
                    │  Noise IK end-to-end: LAN · Tailscale · gateway relay  │
                    └────────────────────────────────────────────────────────┘
```

- **Home.** The computer where a project was added. It runs everything for that project, under its own autonomy dial, Action Catalog, provider accounts and keychain.
- **Remote.** Any other paired computer, looking at or acting on that project. It sends commands. It never runs the project's work itself.
- A computer is home for its own projects and a remote for everyone else's, at the same time.
- Both directions are symmetric: pairing A with B lets each use the other as a remote, unless one side sets the other to read-only or revokes it.

## 3. What already exists, and the gaps

| Piece | Where | Reused for |
|---|---|---|
| Saqr host identity: Ed25519 signing + X25519 Noise key | `crates/tamma-saqr/src/keys.rs` | Transport identity of each computer |
| Phone pairing: invitation, SAS, approval, revocation, generation fences | `crates/tamma-saqr/src/service.rs`, [MOBILE-REMOTE-AND-E2EE-RELAY.md](./MOBILE-REMOTE-AND-E2EE-RELAY.md) | Pairing core |
| Computer pairing (#127) | `crates/tammad/src/ipc/saqr.rs` (`device.peer.connect` / `.complete`) | Desktop-to-desktop pairing. Today it needs a pasted link and the same signed-in account, and allows only `peer.*` messages. |
| LAN listener + mDNS, Cloudflare relay with sealed holding | `crates/tammad/src/ipc/gateway/`, `packages/saqr-relay` | LAN route and the relay behind the gateway |
| Remote allowlist and `REMOTE.PTY_FORBIDDEN` | `crates/tamma-saqr/src/allowlist.rs` | Replaced by per-method remote classes (§6.1). The phone list stays. |
| Remote attribution: principal `device:<id>`, `REMOTE.COMMAND.ACCEPTED`, receipts per (device, command id) | `crates/tammad/src/ipc/saqr.rs` | Device-attributed commands |
| Cards: `task.respond` with `expected_revision`, first answer wins | `crates/tamma-workflows/src/tasks.rs` | Remote answers |
| Seat + device proof (`x-tamma-dpop` by `device.key`) | `crates/tamma-brain-client` | Gateway address book and relay admission |
| `device.json` (`dev-<uuid>`) | `crates/tamma-brain-client/src/device.rs` | The one computer id |
| `/v1/workflows/active`, ongoing-workflows store (the server wins) | `crates/tamma-workflows` | Unchanged. The home keeps calling it. Remotes see the results through the home. |
| Secret path rules | `crates/tamma-sensitive-paths` | Refusing secret files to remotes |

Gaps:

- Paired computers can't read, chat, answer or operate.
- The Desktop UI talks to only one daemon.
- Nothing links a computer's Saqr ids to its `dev-…` id. Local actions don't record a computer.
- Pairing needs the same signed-in account and a pasted link. There is no Tailscale route.
- The relay isn't behind the gateway and doesn't know seats.
- There is no remote file read, only `diff.read`.
- Adding a project (#287) runs in the Desktop shell, so another computer can't ask for it.
- The seat (`brain/session.dat`), `device.key` and the Saqr root key (`saqr.key`) are 0600 files, not keychain items.
- Log redaction (`crates/tamma-core/src/redact.rs`) removes tokens, but not emails or paths.
- `devruns_resume` never calls `/workflows/active`.

## 4. Architecture: remote client inside `tammad`

### 4.1 One connection owner per paired computer

The remote side of the connection lives in the local `tammad`, not in the webview. The webview never holds keys. This matches T3's rule of one connection owner per environment.

- For each paired computer, `tammad` runs a **connection supervisor**. It owns the Saqr session, route choice, retries and the event subscription.
- **Computer-targeted IPC.** Every Desktop → `tammad` IPC call may carry `computer_id`:
  - absent or equal to this computer: the call runs locally, as today;
  - otherwise: `tammad` checks the method's remote class (§6.1), wraps the call as a Saqr remote command with a fresh UUIDv7 `command_id`, sends it over the session, and returns the home's reply.
- **Events.** The UI subscribes per computer. For a remote, `tammad` forwards the home's `events.resume` subscription pages, tagged with `computer_id`. The Desktop projection store keys every item by `computer_id`, so views label and route it.
- **Cache.** `tammad` keeps the last snapshot and cursor per remote computer in memory, and in `TAMMA_HOME/remotes/<device_id>.cache` for cold starts.
  - It is read-only, shown as "Last seen 14:02", and never overwrites newer live data.
  - It is deleted on revoke or unpair.
  - It is a display cache, not a replica: nothing is edited in it.

### 4.2 Routes and retries

Each paired computer has an **ordered route list**, as in T3:

1. LAN address;
2. Tailscale address;
3. gateway relay.

Rules:

- **First route that works wins.** Each direct route is first checked with the unauthenticated bundle request (`0x01`), which must show the pinned host id before any session opens. A different machine on an old LAN address gets nothing.
- **Upgrade in the background.** While connected over a later route, the supervisor checks the earlier ones and moves the session up when one works. A route that fails waits out a cooldown, so a flaky network can't bounce the connection.
- **Learned routes.** A connected home reports the LAN and tailnet addresses it is bound to. The remote saves them as learned routes and drops ones the home stops reporting. Routes the person typed are never touched. Loopback is never a route.
- **Backoff.** Jittered exponential backoff, capped at 5 minutes. It is reset only after a connection stays up. A network change, wake from sleep, or the person pressing Retry starts a check right away.
- **Transport health and data freshness are separate.** "Connected" means the session works. Each list also shows its own state, such as "loading" or "out of date".
- **No automatic replay of mutations on reconnect.** A command whose outcome is unknown is retried with the **same** `command_id`. The home's receipts make it run at most once.

## 5. Identity and attribution

### 5.1 One id per computer

The id is the `dev-…` `device_id` from `device.json`.

- It is created locally on first use, with no seat needed. This design makes `tammad` call `DeviceIdentity::load_or_create` at startup instead of only at sign-in.
- It is random and not derived from the computer's name.
- Signing in registers it with the seat (existing).
- The Saqr host keys stay as the transport identity. During pairing, each side sends its `device_id` inside the Noise-protected pairing messages. The other side stores it on the paired device row in a new `brain_device_id` column.
- With a seat, `device_id` is also checked against the gateway directory.
- A key rotated after a revoke gives a new id. That computer must pair again. There is no migration machinery.
- Phones keep their Saqr device ids.

### 5.2 Every action records its computer

- A new nullable `device_id` column goes on `dcb_events` and `command_receipts` (store migration `0005`; old rows stay null).
- Local commands stamp this computer's id.
- Remote commands stamp the sender's `brain_device_id`. It is taken from the authenticated session, never from a field the sender supplies. Today's `peer.message.deliver` binds its sender the same way.
- Sibling fields record who answered or approved:
  - `tasks.resolved_by` gains `resolved_on_device_id`;
  - thread approvals and requirements `answered_by` gain `answered_on_device_id`.
- Brain calls the home makes for a remote's answer carry `on_device_id` (§12.1), so server-side events record the clicking computer too.
- The UI shows "Sent from Windows PC" and "Approved on Mac Studio", using the paired label, never the OS computer name.

## 6. What a remote can do

### 6.1 Remote classes

T3 makes every RPC declare its required scope. We do the same with a closed table: every IPC method declares one **remote class**. Methods not in the table are `local_only`. `Saqr::commit` checks the class before dispatch, which replaces today's rule that paired computers may only send `peer.*`.

| Class | Allowed for | Examples |
|---|---|---|
| `read` | Full and read-only remotes | `project.list` (new: id, name, repo identity hash; no path), `thread.list` / `get` / `read` / `messages`, `workflow.list` / `read` / `status`, `inbox.list`, `task.inbox`, `document.list` / `get`, `diff.read`, `worktree.list` / `diff`, `remote.file.read` / `remote.file.tree` (new, §6.3), `quota.read`, `provider.usage.totals`, `events.resume`, `command.status`, `requirements.list`, `devruns.list` |
| `operate` | Full remotes only | `orc.chat` / `prompt` / `steer` / `stop`, `thread.send` / `steer` / `interrupt` / `delegate` / `respond`, `task.respond`, `provider.turn.approval.respond`, `workflow.start` / `cancel` / `resume`, `requirements.respond` / `cancel`, `devruns.respond` / `cancel`, `worktree.create` / `checkpoint` / `restore` / `integrate`, `peer.*`, the add-project methods and `project.remove` (§6.5, §12.3), project settings (§6.6), `secret.provide` (Phase 3, §6.7), `handoff.receive` (Phase 6) |
| `local_only` | Never remote | See §9.4 |

- **Full** is the default for a paired computer.
- **Read-only** is a per-device toggle on the home, in Settings → Devices.
- Classes are one-way: the Mac can set the PC to read-only while the PC gives the Mac full use.

### 6.2 Approvals run on the home

- An approval answered from a remote is applied on the home, through the home's governance. This includes always-escalate items. There is no "approve only at the home" rule.
- The approved action then runs on the home, with the home's credentials.
- The event records both computers: `device_id` (the sender) and the run's home.
- Cards keep first-answer-wins. A late answer from another computer gets "Already answered on Mac Studio".
- **Brain runs:** the home owns the device-bound run token. A remote's answer travels to the home like any other command. The home then calls `/v1/workflows/respond` with `on_device_id`. Tokens never leave the home.

### 6.3 Files and diffs

- `diff.read` exists today.
- New `remote.file.tree {project_id, worktree_id?, dir?, cursor?}` and `remote.file.read {project_id, worktree_id?, path, offset?, length?}`:
  - They resolve `path` relative to the project root or a worktree, and refuse anything that resolves outside it, including through symlinks.
  - They refuse files that `tamma-sensitive-paths` marks `secret` (`.env`, private keys, credential files) with `REMOTE.SECRET_PATH`.
  - They return pages of at most 512 KiB, under the 1 MiB frame cap.
- Remote replies pass through the token scrubber in `redact.rs` before sealing. That is defence in depth, in case an agent printed a key into its output.

### 6.4 Owner offline

- Operate commands to a sleeping home can be **queued**:
  - in the remote's local outbox while there is no route;
  - or sealed and held by the gateway relay when the remote is online and the home isn't.
- Queued commands expire after **24 hours**. That matches the relay's existing `HOLD_TTL_MS`.
- The UI shows "Sends when Mac Studio is back".
- When the home applies a queued answer, the normal revision and wait checks run. A stale one fails safely with a conflict, and the sender is told.
- Read methods are never queued.

### 6.5 Adding a project on another computer

From any paired computer with Full access, or from a paired phone, you can add a new project on another computer. The project's home is then that computer, and all its work runs there. This follows T3 Code's add-to-machine flow (`AddProjectToMachineDialog`, `useAddProjectTargets`). T3 offers it only for cloning an existing project. We offer every add option.

**The dialog**

Add project gets a **Computer** selector. It defaults to this computer and lists:

- this computer;
- every connected paired computer that gives this one Full access and allows adding projects.

The options are the same as the local ones from #287, but each runs on the chosen computer:

| Option | Runs on the target | What the remote sends |
|---|---|---|
| Local folder | Browse the target's allowed folders (below), pick one, add it | `{root_id, rel_path}` |
| New project | `<projects root>/<name>`, then `git init` | `{name}` |
| From GitHub or GitLab | The target's own connectors list repositories. The target clones with its own git credentials. | `{account_id, repo_id}` |
| Git URL | Clone into the target's projects root | `{url, name?}` |
| Start without a project | A scratch thread on the target | `{}` |

**Where the steps run**

- #287 stays as it is: these steps run in the Desktop shell process (`apps/desktop/src-tauri/src/project_create.rs`), behind `AddProjectTarget`. For a remote target, the target's `tammad` must run them instead.
- So Phase 2's first step moves these into a shared crate that the daemon runs. The shell calls the same crate:
  - the name, URL and root rules;
  - the git hardening (no hooks, protocol allowlist, no prompts, cleaned environment);
  - `git init`, clone, progress and cancel.
- The projects-root setting moves into `tammad`'s config, and the shell reads it from there.
- #287's `AddProjectTarget` seam gets a second implementation, "a paired computer", which calls the remote methods in §12.3.
- The native folder dialog stays local-only.

**Removing a project from a remote**

- `project.remove` is `operate`, like adding. It removes the project from Tamma on its home, never from the disk. No remote method deletes files or folders.
- The event records the sender's `device_id`.
- The home shows "Windows PC removed project api from Tamma". The folder stays where it was, so the project can be added again.
- Read-only computers can't remove projects.

**Remote folder browsing**

There is no general remote file system access. A remote can browse only **browse roots**:

1. the target's projects root;
2. folders listed on the target under **Settings → Devices → Folders other computers can browse**. Each is added on the target itself, with its native folder dialog. The list is empty by default.

Nothing else is browsable: no home folder, no drive list, and no existing project folders (they are already projects).

Request and response:

```jsonc
// project.browse
{ "root_id": "r-…", "rel_path": "clients/acme"?, "cursor": "…"? }
// → { "root_id": "r-…", "rel_path": "clients/acme",
//     "entries": [ { "name": "api", "is_git_repo": true, "is_project": false, "has_children": true } ],
//     "next_cursor": "…" | null }
```

Limits:

- **Folders only.** No files, sizes, dates or contents.
- **One level per request,** at most 200 entries per page, sorted by name.
- **Paths:**
  - `rel_path` is relative to a `root_id`, at most 8 levels deep and 1,024 bytes.
  - It is refused if it has an empty part, `.`, `..`, a leading `/` or `\`, a drive letter, a NUL, or a control character.
  - No absolute path from a remote is ever accepted.
- **The resolved folder must stay inside the root.** It is checked after resolving symlinks. Symlinked folders that point outside the root are left out of listings.
- **Left out of listings:** dot-folders, `TAMMA_HOME`, OS folders, and anything `tamma-sensitive-paths` classes as secret.
- **Display paths:** roots are shown as `display_path` with the home folder written as `~`. Entry names are plain names.
- **Rate:** at most 10 browse requests per second per remote device.
- **Logging:** browse requests and results are never logged or put in events. Only the method name and `root_id` appear in the `REMOTE.COMMAND.ACCEPTED` record.

**Clones**

- They use the target's own git credential helper or ssh agent, and the target's own connectors.
- No token, key or credential crosses machines.
- The repository list comes from the target's `connector.account.resources`, reduced to `{repo_id, full_name, private, updated_at_ms}`.
- Progress events (`project.clone.progress`: request id, phase and percentage only) are forwarded to the computer or phone that asked.
- Limits: one clone at a time per remote device, two at once on a target from remotes. Either side can cancel.
- If git can't sign in on the target, the clone fails with `PROJECT.CLONE_AUTH`. The remote shows "Sign in with git on Mac Studio".

**What the target shows**

- A notification: "Windows PC added project api here".
- The project row records `added_from_device_id`, and the `PROJECT.ADDED` event carries `device_id`.
- A setting, **Let other computers add projects here**, is on by default. When it is off, every add method answers `REMOTE.ADD_PROJECT_OFF`.
- Read-only computers can't add projects.

**Phones**

- The phone apps get **Add project on <computer>**, from the project list of each paired computer.
- A phone is paired directly with each computer. It calls the same Saqr remote methods (§12.3) over its existing session, all live-only.
- The phone allowlist (`allowlist.rs`) gains these methods. Phones keep every other restriction.
- Phones can't use "Local folder" outside the browse roots either.

### 6.6 Project settings from a remote

Project settings are `operate`, as in T3 Code. They are recorded with the sending computer's `device_id` like any other command.

- **Allowed:**
  - `project.test_command` and `project.lint_command`;
  - `project.jev_reasoning.set`;
  - project-scoped `config.set_local` / `config.reset_section`.
- **How a project is named:** a remote names it by `project_id`. The home resolves that to its own folder. A `repo_path` sent by a remote is refused, so a remote can't write settings for a folder that isn't one of the home's projects.
- **App-wide settings stay per computer in v1** and are `local_only`:
  - the autonomy dial (`config.autonomy`);
  - providers and accounts (`provider.*` writes);
  - roles (`provider.roles.set`) and routing;
  - budgets, prompts (`config.prompt_*`), `governance.*`, `remote.*`;
  - any `config.set_local` without a project.
- **App-wide keys can't be set per project either.** A project-scoped write to one of those sections (autonomy, providers, roles, routing, remote, governance) is refused with `REMOTE.APP_SETTING`.
- **Visibility on the home:** the project's settings page shows "Changed from Windows PC" next to the value.

### 6.7 Credentials typed on a remote (Phase 3)

Sometimes a run on the home needs a credential, for example a provider key or a secret the project's tools ask for. Safe secret requests come from #125.

- **Phases 1 and 2:** the remote shows the card as **Needs you on Mac Studio**, and the credential is entered on the home.
- **From Phase 3:** it can be typed on the remote, as follows.

1. **The home asks.** It creates the secret request with:
   - a `request_id`;
   - a target, which names where the value will be stored (a keychain item on the home). The target is never a value;
   - a one-time X25519 key pair for this request only;
   - an expiry of 10 minutes.

   The card the remote receives carries `{request_id, label, target_kind, ephemeral_public, expires_at_ms}`.
2. **The remote seals it.** The person types the value into a password field on the remote. The webview passes it once to the local `tammad`, which seals it straight away to `ephemeral_public`, with the request id and the remote's `device_id` bound as associated data. The plaintext buffer is zeroed.
3. **The remote sends it.** `secret.provide {request_id, sealed}` goes over the Noise session, so it is encrypted twice.
   - It is **live-only, never queued or held.** If the home is offline, the remote refuses and keeps nothing.
4. **The home stores it.** The home opens it with the one-time key, then deletes that key. It writes the value only to its OS keychain and zeroes the buffer. It records `SECRET.PROVIDED {request_id, target_kind, device_id}`, which holds no value.
   - The request is single use. A second `secret.provide` for the same id gets `SECRET.REQUEST_CLOSED`.

The remote never keeps or logs the value:

- It is not in drafts, the cache, events, receipts or crash reports.
- The `REMOTE.COMMAND.ACCEPTED` record holds only `param_keys`, and the receipt result is `{stored: true}`.

The general `provider.account.credential.set` / `env.set` methods stay `local_only`. A remote can only answer a request the home made.

## 7. Transports and pairing

### 7.1 LAN pairing by code (no seat)

1. On the home: **Settings → Devices → Add a computer → Show a code.**
   - The home turns on the LAN listener for 5 minutes if it is off.
   - It creates a Saqr invitation.
   - It shows a 10-character Crockford code (50 bits), grouped `XXXXX-XXXXX`.
   - The code encodes a 2-character host fingerprint prefix and the invitation key.
2. On the other computer: **Add a computer → Enter a code.**
   - It browses mDNS `_tamma-saqr._tcp`.
   - It fetches each candidate's signed bundle (`0x01`) and keeps the one whose fingerprint matches the prefix.
   - It runs the Saqr pairing request, bound to the invitation key.
3. **Both screens** show the same 4-character SAS and the other computer's label. The person approves on **both**. Either side can reject.
4. Pairing finishes in both directions. Each computer stores the other as a paired computer with Full use.

Rules:

- **No seat needed.** The human approval on both screens is the trust root.
- If both computers are signed in to Tamma AI and the accounts differ, pairing is refused. This is a cheap guard against pairing with someone else's computer.
- The code is single-use. It expires after 5 minutes, or after 5 failed attempts (existing `maxPairingAttemptsPerIntent`).

### 7.2 Tailscale

This follows T3's `packages/tailscale`, re-implemented in Rust.

- When the `tailscale` CLI is present and running, `tammad` reads `tailscale status --json`. It takes this computer's tailnet IPv4 (100.64.0.0/10), its MagicDNS name, and online peers.
- The LAN listener also accepts tailnet addresses. Learned routes include them, so a pair made at home keeps working from a café over the tailnet.
- **Pairing over Tailscale:** the same code flow. When mDNS finds nothing, the other computer checks its online tailnet peers on port 47321 for the matching bundle. It checks at most 32 peers, 2 seconds each.
- Tailscale is a route only. It grants no authority: the Saqr session and pairing still decide everything.

### 7.3 The Tamma AI gateway: address book and encrypted relay

With a seat:

- **Address book.** Each computer publishes its public pins (host id, fingerprints, relay handle) and its label to `brain.tamma.dev`. Every computer of the seat can list them (`/v1/devices/list`).
  - The list shows your computers and whether they're online.
  - It doesn't pair anything by itself.
  - The address book is metadata only.
- **Relay.** The existing Saqr relay Worker moves behind the gateway at `wss://brain.tamma.dev/v1/relay/hosts/{handle}/connect`. The Brain edge router forwards to it through a service binding.
  - Admission adds a seat device proof, so only computers of the same seat can reach each other's mailbox.
  - The Worker still sees only routing headers. Envelopes stay Noise end-to-end. The existing opacity gate stays.
  - The relay is the last route in each list.
- **Pairing across networks.** When the computers can't see each other on LAN or Tailscale, the code is redeemed through the gateway. The same 10-character code is used, but here it holds only the invitation key; the gateway lookup replaces the LAN fingerprint prefix:
  - the home sends `lookup = HKDF(code, "tamma-pair/lookup")` and its public bundle, with the invitation sealed under `HKDF(code, "tamma-pair/invite")`;
  - the other computer redeems `lookup`. Only devices of the same seat get an answer;
  - the same SAS and approval follow, on both screens.

  The gateway never learns the code or the invitation key.
- **Revoke from anywhere.** `/v1/devices/revoke` (existing) marks a computer revoked in the address book. The other computers apply a local revoke when they next refresh: on start, every 5 minutes, and on a relay `device_revoked` control message.

### 7.4 The pairing code is never logged or put in chat

- It appears only on the home's screen. It is typed only into the other computer's Tamma dialog, a password-style field that isn't saved in drafts.
- It is never in a URL, a log line, an event, or an MCP tool. No agent can read or create one.
- The log redaction gains a pattern for the code's shape, as a backstop.
- The gateway gets only the HKDF lookup.

## 8. Data: what syncs and who wins

Nothing is replicated. A remote reads the home live. "Sync" means every computer shows every paired computer's projects, kept current by event subscriptions.

| Item | Source of truth | Conflict rule |
|---|---|---|
| Projects, threads, documents, worktrees, local runs | The home | Commands are applied on the home in arrival order (last writer wins). Remotes re-read on invalidation. |
| Cards and approvals | The home | First answer wins (`expected_revision`). |
| Brain runs | The Brain cell, through the home's ongoing store | The server wins (existing). |
| Computer labels | The address book (seat), or local pairing rows without a seat | Last writer wins. |
| Project settings (test and lint commands, project-scoped config) | The home | Commands from any computer, applied in arrival order (last writer wins), attributed. |
| App-wide settings: autonomy dial, providers, roles | Each computer | Not synced and not remote in v1. |
| Remote cache | – | Never wins over live data. |

## 9. Security model

### 9.1 How a remote proves it's paired and authorised, on every request

1. **Session.** The remote opens a Noise IK session (`0x03`) with its paired device key and the home's pinned Noise key. The home admits it only if:
   - the device row is `active`;
   - its generation is current;
   - its signing key matches.
2. **Each command.** Every command record carries:
   - a UUIDv7 `command_id`;
   - the device generation;
   - a DPoP proof signed by the device's signing key, binding the method, the channel, `iat` and a unique `jti`.
3. **Before dispatch,** `Saqr::commit` re-checks:
   - admission and generation;
   - the method's remote class;
   - the read-only flag;
   - for desktops, that it is a computer row (`device_kind = desktop`).

   A failure refuses the command with a stable code and runs nothing.
4. **Relay admission** (seat proof plus Saqr routing proof) only lets a frame reach the mailbox. It never authorises a command. As in T3, a relay credential is never a login.

### 9.2 Replay protection

- **Noise transport nonces:** a replayed record fails decryption.
- **DPoP:** the `jti` is cached per device (relay `maxJtiEntries` 4096; host per session), and `iat` must be within 5 minutes in the past and 1 minute in the future.
- **Receipts:** at most one execution per `(device, command_id)`. A duplicate returns the stored receipt with `duplicate: true`, and a different body under the same id is refused.
- **Held frames:** each carries an expiry (24 h), a `(deviceId, dedupeKey)` dedupe, and the device generation, which is checked again on delivery.

### 9.3 Revoke

- **On the home:** Settings → Devices → a computer → **Revoke**. This runs the existing `device.revoke`, which:
  - bumps the generation;
  - deletes the envelope keys;
  - closes live sessions at once;
  - updates the relay allowlist;
  - forgets replay state.

  Frames held for that computer can no longer be opened.
- **From the remote side:** **Forget this computer** deletes the local pairing keys and cache, and sends a best-effort `peer.unpair` so the home revokes too.
- **From any computer of the seat:** `/v1/devices/revoke` (§7.3).
- **Read-only** is a softer step: it takes effect on the next command, with no re-pairing.

### 9.4 What a remote can never do

These methods are `local_only`, whatever the device's setting:

- **Terminals:** `pty.*`, `terminal.*`, `shell.*`, `tty.*`, `provider.account.login.terminal`.
  - Raw terminals are out of scope. A remote terminal would need its own design and an explicit per-computer opt-in, off by default.
- **Secrets and accounts:**
  - `provider.account.*` changes, credentials, env values and sign-in, except answering a home's own secret request through `secret.provide` (§6.7);
  - the seat and Tamma AI sign-in;
  - the `jev` and provider keychain items;
  - secret files (§6.3).
- **App-wide settings:** the autonomy dial, `provider.*` writes (including roles, routing and budgets), `config.prompt_*`, `governance.*` writes, and `config.*` writes without a project. Project settings are allowed (§6.6).
- **Devices:** pairing, approving or revoking other devices, and `remote.config.set`.
- **Projects:**
  - deleting anything on disk. Removing a project from Tamma is allowed (§6.5);
  - browsing outside browse roots (§6.5);
  - any file listing for adding a project: browsing shows folders only;
  - paths outside project roots and worktrees.
- **Maintenance:** backups, restore, daemon update and restart.

### 9.5 How secrets stay on the home

- Work runs on the home with the home's provider accounts, keychain and environment. A remote command names *what* to do, never *with which credentials*.
- No method returns a token, key, credential or env value. Secret files are refused.
- Replies are token-scrubbed before sealing (§6.3).
- Secret requests are shown on remotes as "Needs you on Mac Studio" until Phase 3. From Phase 3, they can be answered from a remote (§6.7): sealed to a one-time key of the home, stored only in the home's keychain, and never kept or logged on the remote.
- The gateway and the relay see no content, tokens or keys. The pairing material they hold is public: bundles and fingerprints. The invitation travels sealed.

### 9.6 Storage and logs

- **Secrets only in the OS keychain.**
  - New secrets go there from the start: in-flight pairing state, and each paired computer's envelope keys under a keychain-wrapped root.
  - The existing file secrets move too: `session.dat`, `device.key` and `saqr.key`. The pattern is the one `provider_keychain.rs` uses: a keychain item scoped by a hash of the state root, with the file migrated once and deleted.
- **No emails or paths in events or logs.**
  - `redact.rs` gains email and home-path replacement on every log line.
  - Remote-command events record method, `param_keys`, ids and computer ids only (existing pattern), never params.
  - A debug-build check fails any event payload that holds an absolute path or an email.

## 10. Hand-off (later phase)

A hand-off moves a thread from one home to another computer that has the **same project**, matched by repo identity hash. Use it when you want the work to *run* elsewhere, not just to be seen there.

- **A git remote is required.** The project's git remote carries the code. There is no direct send. A project without a remote can't be handed off, and the dialog says why.

Steps:

1. **Preconditions.** The thread is idle (**Stop and hand off**, or **Hand off when this turn ends**). The target has the project.
2. **Code.** The source commits work in progress to `tamma/handoff/<short-id>` and pushes it to the remote.
3. **Brain runs.** The source calls `/v1/workflows/transfer {run_token, to_device_id}` for each open run of the thread.
4. **Bundle.** The source sends `handoff.receive` over the session, end-to-end encrypted. It holds:
   - the thread record, messages and documents;
   - open cards;
   - run state without tokens;
   - the branch and commit SHA;
   - the `run_id` / `transfer_id` pairs.
5. **Target.** It fetches the branch into a new worktree, calls `/v1/workflows/claim` for each run (getting its own token), creates the thread with the same `thread_id`, and starts a fresh provider session with a budgeted textual summary, as in T3's portable handoffs. Then it acks.
6. **Finish.** On the ack, the source marks the thread **Moved to <computer>**: read-only, history kept.

On failure: before the ack, the source keeps the thread and cancels its transfers. Unclaimed transfers expire after 15 minutes. Ownership changes only on the ack.

## 11. Gateway cost per computer

These estimates use the existing relay limits (`packages/saqr-protocol/src/protocol.ts`) and an assumed usage pattern. LAN and Tailscale traffic never touches the gateway and costs nothing there.

**Storage:**

| Item | Size | Lifetime |
|---|---|---|
| Address-book row (ids, label, pins, last seen) | about 1 KB | While the computer is on the seat |
| Pairing-code row | about 2 KB | 5 minutes at most |
| Held frames (relay) | Capped at 500 frames / 32 MiB per device, and 1,000 / 64 MiB per host (existing) | 24 hours. Usually empty, or a few KB of queued answers. |
| Hand-off transfer row | about 0.5 KB | 15 minutes at most |

**Relay traffic** (only when no direct route works):

| Pattern | Frames per day | Bytes per day |
|---|---|---|
| Idle connected computer | 3,456 heartbeats (one per 25 s). Answered by the runtime without waking the Durable Object. | about 0.3 MB |
| Light use: lists, a few chats, answering cards | about 2,000 | about 5 MB |
| Heavy use: watching a running thread for 2 hours, diffs and files | about 20,000 | about 50 MB |

**What this means:**

- Workers bill per request and per Durable Object active time, not per byte.
- Hibernation keeps idle computers almost free.
- The main cost driver is DO active time while a remote watches a live run over the relay. Two hours a day of that is about 900 GB-s a day (128 MB × 7,200 s).
- Check that against current Cloudflare Durable Objects pricing before launch. At list prices when this was written, it is well under US$1 per heavy computer per month.
- Existing per-device rate limits bound the worst case: 50 frames/s and 4 MiB/s.
- No device limit in v1. Revisit only if real relay active time is far above these numbers.

## 12. API shapes

New gateway routes are `POST` with JSON, except the relay WebSocket. They carry `Authorization: Bearer <seat JWT>` and an `x-tamma-dpop` proof from the calling device. Ids are 1–256 characters, times are Unix ms, and unknown fields are refused. Errors use the existing `{code, message}` body.

### 12.1 TammaBrain gateway

**Address book** (Phase 4)

```jsonc
// POST /v1/devices/list            (any device of the seat)
// → 200
{ "devices": [ {
    "device_id": "dev-…",
    "label": "Mac Studio",                     // user-chosen; default "Tamma Desktop"; never the OS name
    "platform": "macos" | "windows" | "linux" | "ios" | "android",
    "status": "active" | "revoked",
    "registered_at_ms": 0,
    "last_seen_at_ms": 0,                      // rounded to 1 min
    "relay_online": true,                      // host socket open on the relay now
    "sync": {                                  // public pins; absent until published
      "host_id": "…", "signing_fingerprint": "…", "noise_fingerprint": "…",
      "relay_handle": "…", "updated_at_ms": 0 }
} ] }

// POST /v1/devices/update          (the device itself, or any active device of the seat for "label")
{ "device_id": "dev-…"?,                         // omitted = the caller
  "label": "Mac Studio"?, "platform": "macos"?,
  "sync": { "host_id": "…", "signing_fingerprint": "…", "noise_fingerprint": "…", "relay_handle": "…" }? }
// → 200 { "device_id": "dev-…", "updated_at_ms": 0 }
// The label is 1–64 characters, emails refused, last writer wins. "sync" is accepted only from the device itself.
```

**Cross-network pairing** (Phase 4)

```jsonc
// POST /v1/pairing/codes           (the home)
{ "lookup": "<b64url 32 bytes>",                // HKDF(code, "tamma-pair/lookup"); never the code
  "bundle": { "host_id": "…", "device_id": "dev-…",
              "signing_fingerprint": "…", "noise_fingerprint": "…", "relay_handle": "…",
              "sealed_invitation": "<b64url>" }, // XChaCha20-Poly1305 under HKDF(code, "tamma-pair/invite")
  "expires_in_ms": 300000 }                     // ≤ 300000
// → 201 { "pairing_id": "…", "expires_at_ms": 0 }

// POST /v1/pairing/redeem          (the other computer; same seat only)
{ "lookup": "<b64url 32 bytes>" }
// → 200 { "pairing_id": "…", "bundle": { …as above… }, "expires_at_ms": 0 }
// → 404 "pairing_not_found"    (unknown, expired, used, or another seat's: one answer for all)
// → 429 "pairing_rate_limited" (more than 5 redeems per seat per 5 min)
// Deleted on the first successful redeem. Neither lookup nor bundle is logged.

// POST /v1/pairing/cancel { "pairing_id": "…" } → 200 { "cancelled": true }
```

**Relay** (Phase 4)

```text
GET wss://brain.tamma.dev/v1/relay/hosts/{relay_handle}/connect?role=host|device|pairing&…
  Authorization: Bearer <seat JWT>
  x-tamma-dpop: <device proof, htm GET, htu = the path>
  dpop: <existing Saqr routing proof>           (unchanged relay protocol)
```

- The router checks the seat proof and that `relay_handle` belongs to an active device of the **same seat**. Then it forwards the upgrade to the Saqr relay Worker through a service binding.
- Frames, envelopes, holding (24 h), dedupe and rate limits stay as they are today.
- On `/v1/devices/revoke`, the router sends `device_revoked` to the seat's open host sockets.

**Brain attribution** (Phase 3)

```jsonc
// POST /v1/workflows/respond and /v1/workflows/cancel   (existing; one optional field)
{ …, "on_device_id": "dev-…" }    // the computer where the person clicked; must be an active device
                                  // of the seat, else 400 "bad_on_device". Defaults to the caller.
// POST /v1/workflows/events                               (existing; each event gains)
{ "device_id": "dev-…", "on_device_id": "dev-…"? }
```

**Hand-off** (Phase 6)

```jsonc
// POST /v1/workflows/active          (existing; each run gains)
{ "owner_device_id": "dev-…", "owner_epoch": 1,
  "transfer": { "transfer_id": "…", "to_device_id": "dev-…", "expires_at_ms": 0 }? }

// POST /v1/workflows/transfer        (current owner)
{ "run_token": "…", "to_device_id": "dev-…", "client_request_id": "…" }
// → 200 { "protocol_version": "v2", "run_id": "…", "transfer_id": "…", "expires_at_ms": 0 }
// Root runs only; children follow. 409 "transfer_pending" if one is open. The owner keeps the run until claimed.

// POST /v1/workflows/claim           (target; its device proof is the binding)
{ "run_id": "…", "transfer_id": "…", "client_request_id": "…" }
// → 200 { "protocol_version": "v2", "run_id": "…", "run_token": "…",
//         "owner_device_id": "dev-…", "owner_epoch": 2, "state": { …an /active run… } }
// 404 "transfer_not_found". A repeat with the same client_request_id replays the answer.

// POST /v1/workflows/transfer/cancel { "run_token": "…", "transfer_id": "…" } → 200 { "cancelled": true }
```

`/v1/devices/revoke` also deletes the device's open pairing codes and the transfers addressed to it. `/v1/seats/erase` also deletes the address-book rows.

### 12.2 Tamma Elsa cell (`/internal/brain/v1/*`)

The gateway owns tokens. The cell owns attribution and who a run belongs to.

```jsonc
// Phase 3: every signed call (start, next-step, respond, cancel, events) may carry in "caller":
{ "caller": { …, "device_id": "dev-…", "on_device_id": "dev-…"? } }
// Stored on the run's events; returned in events as device_id / on_device_id.
// respond on a wait already answered → 409 "wait_answered" (a 409 today; this gives it a code).

// Phase 6: instance state gains owner_device_id (initially run_context.device_id) and owner_epoch (1).
// POST /internal/brain/v1/workflows/reassign
{ "caller": { "pool": "desktop", "tenant_id": "…" },
  "run_id": "…", "transfer_id": "…",
  "from_device_id": "dev-…", "from_epoch": 1, "to_device_id": "dev-…", "by_device_id": "dev-…" }
// → 200 { "owner_device_id": "dev-…", "owner_epoch": 2 }
// 409 "owner_changed" on a from_* mismatch. Idempotent on transfer_id. Children follow the root.
// Every later signed call carries caller.owner_epoch; a lower epoch → 409 "owner_changed".
```

### 12.3 Desktop (`tammad` IPC and Saqr)

**Local IPC** (Desktop UI → `tammad`):

| Method | Params → result |
|---|---|
| *(any method)* | Optional `computer_id`. When it names a paired computer, the call is sent there if its remote class allows it. Otherwise it fails with `REMOTE.METHOD_FORBIDDEN` / `REMOTE.READ_ONLY` / `REMOTE.OFFLINE`. |
| `computers.list` | `{}` → `{computers:[{device_id, label, platform, kind: this\|paired\|seat_unpaired, access: full\|read_only, state: connected\|connecting\|offline, route: lan\|tailscale\|relay\|null, last_seen_at_ms}]}` |
| `computers.pair.show_code` | `{}` → `{pairing_id, code, expires_at_ms}`. The code goes to the UI only and is never logged. |
| `computers.pair.enter_code` | `{code}` → `{pairing_id, remote_label, sas}` |
| `computers.pair.approve` / `.reject` | `{pairing_id, sas}` → `{device_id, access}`, or `{rejected:true}` |
| `computers.access.set` | `{device_id, access: full\|read_only}` → `{access}` (home side) |
| `computers.revoke` / `computers.forget` | `{device_id}` → `{revoked:true}` / `{forgotten:true}` |
| `computers.label.set` | `{device_id?, label}` → `{label}` |
| `events.subscribe` | Gains `computer_id`. Pages are tagged with it. |
| `handoff.offer` / `.status` / `.cancel` (Phase 6) | `{thread_id, to_device_id}` → `{handoff_id, state}` |

**Saqr remote surface** (computer → computer): the remote-class table in §6.1, plus:

| Method | Class | Delivery |
|---|---|---|
| `remote.file.tree {project_id, worktree_id?, dir?, cursor?}` → `{entries:[{name, kind, size}], next_cursor}` | read | live |
| `remote.file.read {project_id, worktree_id?, path, offset?, length?}` → `{bytes_b64, size, eof}` | read | live |
| `project.list {}` → `{projects:[{project_id, name, repo_identity}]}` | read | live |
| `peer.unpair {}` → `{ok}` | operate (any paired computer) | live |
| `secret.provide {request_id, sealed}` → `{stored: true}` | operate | live only, never queued or held (Phase 3) |
| Every other `operate` method | operate | live, or queued and held for up to 24 h |
| `handoff.receive {bundle}` → `{ack}` | operate | live (Phase 6) |

**Add a project on another computer** (Phase 2). Computers call these as `computer_id`-targeted IPC. Phones call them directly over their Saqr session. All are `operate`, live-only, never held, and refused for read-only computers and when the target has **Let other computers add projects here** off (`REMOTE.ADD_PROJECT_OFF`).

```jsonc
// project.add.options {}
// → { "allowed": true,
//     "projects_root": { "root_id": "r-root", "display_path": "~/Projects" },
//     "roots": [ { "root_id": "r-…", "label": "Work", "display_path": "~/Work" } ],   // browse roots
//     "accounts": [ { "account_id": "…", "provider": "github" | "gitlab", "label": "…" } ],
//     "git_available": true }

// project.browse { root_id, rel_path?, cursor? }             → see §6.5 (folders only, ≤ 200 per page)

// project.add_folder { root_id, rel_path, name? }            → { "project_id": "…", "name": "api" }
// project.new.preview { name }                               → { "display_path": "~/Projects/api" }
// project.new { name, request_id }                           → { "project_id": "…" }

// project.repos.list { account_id, query?, cursor? }
// → { "repos": [ { "repo_id": "…", "full_name": "org/api", "private": true, "updated_at_ms": 0 } ],
//     "next_cursor": "…" | null }                            // ≤ 50 per page, from the target's connector

// project.clone { request_id, source: { "kind": "account", "account_id": "…", "repo_id": "…" }
//                                   | { "kind": "url", "url": "https://…" }, name? }
// → { "request_id": "…", "display_path": "~/Projects/api" }  // then events on the sender's subscription:
//   project.clone.progress { request_id, phase: "counting"|"receiving"|"resolving"|"checkout", percent }
//   project.clone.done     { request_id, project_id }
//   project.clone.failed   { request_id, code }
// project.clone.cancel { request_id }                        → { "cancelled": true }
// project.remove { project_id }                             → { "removed": true }   // from Tamma only; the folder stays
```

`request_id` is a UUIDv7. A repeat with the same id returns the first result.

Errors (stable codes, never git output):

- `PROJECT.NAME_INVALID`, `PROJECT.EXISTS`, `PROJECT.URL_INVALID`, `PROJECT.PATH_OUTSIDE_ROOT`;
- `PROJECT.CLONE_AUTH`, `PROJECT.CLONE_FAILED`, `PROJECT.CLONE_BUSY`;
- `REMOTE.ADD_PROJECT_OFF`, `REMOTE.READ_ONLY`.

## 13. Phases

One PR per step, each with tests. Each phase is usable on its own.

**Prerequisites, and whether they block Phase 1:**

| Step | Blocks Phase 1? | Why |
|---|---|---|
| P-a. `saqr.key` into the keychain | **Yes** | It guards every remote session, and Phase 1 widens what a session can do. |
| P-b. Email, home-path and pairing-code scrubbing in logs, plus the event-payload check | **Yes** | Phase 1 adds remote commands, labels and codes that pass through the logs. |
| P-c. `session.dat` and `device.key` into the keychain | No. It must land before Phase 4. | Phases 1 to 3 don't need a seat. The gateway relay and address book do. |

**Phases:**

| Phase | What the person gets | Desktop | Gateway | Cells |
|---|---|---|---|---|
| **1. Pair on LAN and work remotely** | Pair two computers on the same network with a code, approved on both screens. Each sees the other's projects in the sidebar, opens their threads and chats in them. Commands run on the home and record the sending computer. Revoke and read-only. | Yes | – | – |
| **2. Add projects on other computers** | From any paired computer or a phone, add a project on another computer: browse its allowed folders, create a new project, or clone from GitHub/GitLab or a Git URL. The project lives and runs there. | Yes (+ iOS/Android screen) | – | – |
| **3. Full remote use** | Start work, answer cards, approve, see diffs and files, change project settings, follow and answer Brain runs on the home. Queued commands for a sleeping home (local outbox, 24 h). Credentials typed on a remote (§6.7, after #125). | Yes | `on_device_id` | `device_id`, `on_device_id` on events |
| **4. Away from home** | Address book, pairing across networks, encrypted relay through the gateway, revoke from anywhere | Yes | Yes | – |
| **5. Tailscale** | Tailnet routes, learned routes, background route upgrade | Yes | – | – |
| **6. Hand-off** | Move a thread to another computer that has the project (git remote required) | Yes | Yes | Yes |
| **7. Phones** | The phone apps use the same remote classes and connection model for everything else | Yes (+ iOS/Android) | – | – |

Phases 4 and 5 are independent and can swap order.

**Phase 1 steps** (after P-a and P-b):

1. **One computer id and attribution.**
   - `load_or_create` at startup.
   - Migration `0005` (`device_id` on events and receipts), with stamping on every local and remote path.
   - `brain_device_id` on Saqr device rows, sent during pairing.
   - `resolved_on_device_id` / `answered_on_device_id`.
   - Tests: every command path stamps; a sender-supplied field can't spoof the stamp.
2. **Remote classes.**
   - The per-method class table.
   - The class and read-only check in `Saqr::commit`, replacing the `peer.*`-only rule.
   - `project.list`.
   - Tests: every method in every class, for full and read-only, and that every terminal and secret method stays refused.
3. **LAN pairing by code.**
   - `computers.pair.*`, mDNS discovery with a fingerprint-prefix match.
   - Approval on both screens, symmetric pairing rows.
   - Refuse mismatched signed-in accounts.
   - Settings → Devices UI.
   - Tests: two daemons pair over loopback LAN; wrong code; expiry; attempt limit; one side rejects; the code never appears in logs.
4. **Connection supervisor and computer-targeted IPC.**
   - One supervisor per paired computer (LAN route).
   - `computer_id` on IPC, event forwarding, and the display cache.
   - Tests: forwarding, reconnect with the same `command_id`, offline state, cache never overwriting live data.
5. **Remote projects, threads and chat in the UI.**
   - The sidebar grouped by computer, remote thread view, chat composer.
   - "Sent from …" labels.
   - Tests: Vitest for the projection keyed by computer; an end-to-end chat from one daemon to the other's project, attributed on both.
6. **Revoke and read-only.**
   - Settings → Devices actions; Forget on the remote side.
   - Tests: revoke closes live sessions at once; read-only refuses operate methods on the next command.
7. Also in Phase 1: `devruns_resume` calls `/workflows/active`. That is a gap found while writing this doc.

**Phase 2 steps** (after #287 merges unchanged):

1. **Shared project-create crate.**
   - Move #287's rules, git hardening, `git init`, clone, progress and cancel out of `project_create.rs` into a shared crate that `tammad` runs and the shell calls.
   - Move the projects root into `tammad`'s config.
   - Tests: #287's tests move with the code and pass unchanged; the shell still works.
2. **Browse roots and `project.browse`.**
   - The target's setting and list of browsable folders.
   - Listing that is folder-only, paged and confined to the root.
   - Tests: `..`, absolute paths, drive letters and symlinks out of the root are refused; dot-folders, `TAMMA_HOME` and secret paths are left out; paging; the rate limit.
3. **Remote add methods.**
   - `project.add.options`, `project.add_folder`, `project.new`, `project.repos.list`, `project.clone`, `project.clone.cancel` and `project.remove`, as `operate`.
   - Clone progress forwarded to the sender.
   - `added_from_device_id` and the target notification.
   - **Let other computers add projects here.**
   - Tests: an end-to-end add of each kind from one daemon to another; the setting turned off; read-only refused; the clone limits; no URL or path in logs or events.
4. **Desktop dialog.**
   - The Computer selector and the paired-computer `AddProjectTarget`.
   - Tests: Vitest for each option against a remote target, and for errors shown in English and Arabic.
5. **Phone screens.**
   - "Add project on <computer>" in the iOS and Android apps, one PR each.
   - Phone allowlist entries.
   - Tests: the apps' existing transport fakes, plus a Rust test that a phone session can add a project and still can't reach anything else.

## 14. Rules check

| Rule | Where it holds |
|---|---|
| No tokens, keys or file contents leave a computer unless the owner turns that on | Tokens and keys never leave (§9.5). File contents leave only to computers the person paired, which is the explicit opt-in. The pairing screen says so: "This computer will be able to see and use your projects here, including files and diffs. It can't see your secrets." Secret files are refused. A credential typed on a remote (Phase 3) goes only to the home that asked for it, sealed to a one-time key, and is kept only in the home's keychain. The gateway sees none of it. |
| The pairing code is never pasted into chat and never logged | §7.4 |
| Every action records which computer did it | §5.2 |
| Simple conflicts | §8: the home wins, first answer wins, the server wins, last writer wins |
| No emails or paths in events or logs; secrets only in the keychain | §9.6, P-a to P-c |

## 15. T3 Code: what we took and what differs

- **Taken:**
  - Environments: the project's computer runs everything, and other clients connect to it.
  - Identity is separate from the route. Ordered routes, background upgrade, learned routes, cooldowns, jittered backoff capped at 5 minutes (`remote.md`, `connection-runtime.md`).
  - Transport health is separate from data freshness. Cached data never overwrites live data. Mutations are never replayed automatically.
  - Every method declares what it needs, and a relay credential is never a login (`environment-auth.md`).
  - Tailscale is a route, not an environment type.
  - Hand-offs are budgeted textual summaries (`context-handoffs.md`).
- **Different:**
  - Each Tamma computer is both a home and a remote, so pairing is symmetric and approved on both screens.
  - The remote client lives in `tammad`, not the webview, so keys stay out of the UI.
  - T3 stores pairing codes in plaintext and has no auth rate limits. Ours never reach a server: the gateway gets an HKDF lookup and attempts are limited.
  - T3 attributes actions to sessions. We stamp a computer id on every event.
  - T3's `filesystem:read` allows any file the server user can read. Remote file reads here stay inside project roots and worktrees, and refuse secret files.
  - No SSH launcher. The relay sits behind our own gateway rather than as a separate cloud account.

## 16. Open product questions

None. The owner answered every question raised in this review: sync without a seat, default access, approvals, hand-off, offline answers, settings, device limits, adding and removing projects on another computer, and credentials from a remote.
