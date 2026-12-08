# Multi-device sync: your other computers as remotes

**Status:** Proposed design, revised after the owner's answers on #284 and the security review, including adding projects on other computers. No code yet. Phase 1 starts only after this doc is reviewed and merged.
**Not on the v0.1.26 release path.**

One person uses Tamma Desktop on several computers: Mac and Windows now, phones later. On any of them they should be able to:

- see the same projects, threads, workflow runs, cards and approvals;
- chat, start work, answer cards and approve, wherever the work runs;
- hand a thread off to another computer (a later phase);
- drive another computer's daemon remotely.

The model is T3 Code's environments. Its docs were read for reference only (`remote.md`, `connection-runtime.md`, `environment-auth.md`, `t3-connect.md`, `context-handoffs.md`, `packages/tailscale`). No T3 code is copied. §16 lists what we took and what differs.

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
- **#127 pairing was one-way (fixed in #288).** Both computers now write the symmetric row for the pair, keyed by one device id: the other computer's device key, pins of its host keys (`remote_signing_public`, `remote_noise_public`), its `brain_device_id` and relay handle, this computer's own device keys for the pair (wrapped) and the shared envelope secret (wrapped). The rows are completed by a two-way exchange inside the first Noise IK session (`service/two_way.rs`), so either side can open a session to the other after a restart (`Saqr::open_peer_session`). Rows paired before #288 report `DEVICE.REPAIR_REQUIRED` and need pairing again. The PAKE flow in §7.1 replaces the link and 4-character SAS later; it writes the same row.
- **The Desktop UI talks to one daemon only.** See `apps/desktop/src-tauri/src/daemon_link.rs` and `daemon_ops.rs`.
- **Nothing records which computer acted.** Nothing links a computer's Saqr ids to its `dev-…` id. Domain writes go through per-crate outbox tables (workflows, threads, connectors) under internal principals such as `tammad.workflows`. The respond paths for requirements, dev runs and thread approvals hardcode `"person"`.
- **Phones and computers share one check.** `frame()` and `envelope_ingest()` check the phone allowlist before they know the device kind.
- **Pairing is narrow.** It needs the same signed-in account and a pasted link. There is no Tailscale route.
- **The relay** isn't behind the gateway and doesn't know seats.
- **Files:** there is no remote file read, only `diff.read`.
- **Adding a project** (#287) runs in the Desktop shell process.
- **The OS computer name no longer leaks.** `device.list` (`hostName`) and `peer_connect` send the person's `remote.host_label`, or "This computer"; `computer_name()` is gone (#294).
- **Bugs.** Bugs in code that already exists are listed on their own in §14, so they can be fixed separately.

## 4. Architecture: remote client inside `tammad`

### 4.1 One connection owner per paired computer

The remote side of the connection lives in the local `tammad`, not in the webview. The webview never holds keys. This matches T3's rule of one connection owner per environment.

- **Connection supervisor.** For each paired computer, `tammad` runs one. It owns the Saqr session, route choice, retries and the event subscription.
- **Computer-targeted IPC.** Every Desktop → `tammad` IPC call may carry `computer_id`:
  - absent or equal to this computer: the call runs locally, as today;
  - otherwise: `tammad` checks the method's remote class (§6.1), wraps the call as a Saqr remote command with a fresh UUIDv7 `command_id`, sends it over the session, and returns the home's reply.
- **Only the person, never an agent.** Two kinds of call need a `UserSessionKind::DesktopCapability` session whose peer process is not an agent descendant (`is_agent_descendant` in `governance.rs`):
  - every `computer_id`-targeted call, reads included;
  - every `computers.*` call.

  So an agent running on A can't reach B through A's daemon, or pair, revoke or relabel computers. Agent tools that work across computers would need their own design.
- **Shell plumbing.** The Desktop shell's `daemon_ops.rs` (op → method mapping) and `daemon_link.rs` (the daemon connection) carry `computer_id` through unchanged. They never open a second connection.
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
- **No automatic replay of mutations on reconnect.** A command whose outcome is unknown is retried with the **same** `command_id` and the same body. The home's receipts make it run at most once (§9.2).

### 4.3 Remote events: invalidate, then re-fetch

`events.resume` returns only `{seq, type}`, and a snapshot flag past 128 events. Remotes use it as an invalidation signal. They never treat an event as content.

- **Subjects.** For desktop remotes, each event in a page gains a `subject`: `{kind: thread|run|worktree|workflow|project, id}`, the most specific item it names, in that order.
  - Event types come from a closed list of families: `PROJECT`, `THREAD`, `SUBTHREAD`, `ORC`, `TASK`, `APPROVAL`, `WORKFLOW`, `REQUIREMENTS`, `DEVRUN` and `WORKTREE`. Anything else (computer use, browser, terminal, repository hygiene, unknown types) is dropped before sealing.
  - A page reports `hasMore` when the home has more events after it; a malformed cursor is refused.
  - Payloads are never forwarded.
- **Re-fetch.** The remote re-fetches only the affected item with the `read` methods: `thread.messages {after}`, `inbox.list`, `workflow.read`, `project.list`, and so on. Fetches are coalesced to at most 4 per second per item.
- **Snapshot.** A gap over 128 events, an unknown store or a cursor ahead of the home returns `snapshot: true`. The remote then re-fetches the lists the UI is showing: the project list, the open thread and the inbox.
- **Chat in Phase 1.** Messages appear when the home commits them. There is no token-by-token streaming of provider output to remotes; that would be a later, separate stream.
- **Idle streams pause.** When the UI hasn't shown any of a computer's items for 2 minutes, the remote ends its subscription and keeps only the transport heartbeat. It subscribes again from its last cursor when a view opens. This keeps relay costs down (§11).

## 5. Identity and attribution

### 5.1 One id per computer

The id is the `dev-…` `device_id` from `device.json`.

- **Creation.** `tammad` already loads or creates it at startup (`BrainService::open` in `daemon.rs`), with no seat needed. This design exposes `device_id` on its own, whether or not Tamma AI is on.
- It is random and not derived from the computer's name.
- **Seat.** Signing in registers it with the seat (existing). With a seat, it is also checked against the gateway address book.
- **Link to Saqr.** The Saqr host keys stay as the transport identity. During pairing, each side sends its `device_id` inside the authenticated pairing handshake (§7.1), and the other side stores it.
- **Rotation.** A key rotated after a revoke gives a new id. That computer must pair again. There is no migration machinery.
- **Phones** keep their Saqr device ids.

### 5.2 Every action records its computer

- **Store columns.** A new nullable `device_id` column goes on `dcb_events` and `command_receipts` (store migration `0006`; `0005` is the append-only no-replace guard; old rows stay null). `NewEvent` and `AppendRequest` gain the same field.
- **Request context.** Domain writes don't append events directly: they write per-crate outbox rows (`tamma-workflows`, `tamma-threads`, `tamma-connectors`) that are drained into the store under internal principals. So the computer id is threaded through:
  1. The IPC and Saqr layers build a request context with `origin_device_id`.
  2. It is passed into the domain calls.
  3. Each outbox table gains an `origin_device_id` column.
  4. The drain copies it into `NewEvent.device_id`.
- **Who stamps what.**
  - Local commands stamp this computer's id.
  - Remote commands stamp the sender's `brain_device_id`, taken from the authenticated session, never from a field the sender supplies. Today's `peer.message.deliver` binds its sender the same way.
- **Answers and approvals:**
  - `tasks.resolved_by` gains `resolved_on_device_id`;
  - `thread_approvals` gains `answered_by` (person or automation) and `answered_on_device_id`;
  - `requirements_runs` and `dev_runs` gain `answered_on_device_id`. Their respond paths, which hardcode `"person"` today, take both values from the request context.
- **Brain.** Calls the home makes for a remote's answer carry `on_device_id` (§12.1), so server-side events record the clicking computer too.
- **Labels.** The UI shows "Sent from Windows PC" and "Approved on Mac Studio", using the paired label. `computer_name()` is removed from `device.list` and `peer_connect` in Phase 1, so the OS computer name never crosses.

## 6. What a remote can do

### 6.1 Remote classes

T3 makes every RPC declare its required scope. We do the same with a closed table: every IPC method declares one **remote class**. Methods not in the table are `local_only`.

**Dispatch by device kind.** `frame()` and `envelope_ingest()` load the device row first, then branch:

- **Phones** keep the phone allowlist (`allowlist.rs`).
- **Computers** use the remote-class table, which replaces today's rule that they may send only `peer.*`.
- **Held commands from computers** use a new envelope `Purpose::DesktopRemote`, separate from `PhoneToHost` and the existing `DesktopPeer`. A phone envelope can never carry a computer command, and the reverse.

| Class | Allowed for | Methods |
|---|---|---|
| `any` | Every paired computer, read-only included | `peer.unpair`, `remote.ping`, `command.status` |
| `read` | Full and read-only remotes | `project.list` (new: id, name, repo identity hash; no path), `project.jev_reasoning.get`, `thread.list` / `get` / `read` / `messages`, `workflow.list` / `read` / `status`, `inbox.list`, `task.inbox`, `document.list` / `get`, `diff.read`, `worktree.list` / `diff`, `remote.file.tree` / `remote.file.read` (new, §6.3), `quota.read`, `provider.usage.totals`, `events.resume`, `requirements.list` / `get`, `devruns.list` / `get`, `brain.run.list` / `status` / `events` / `pending` |
| `operate` | Full remotes only | Chat and threads: `orc.chat` / `prompt` / `steer` / `stop`, `orc.approve_start`, `thread.create` (a scratch thread when it has no `project_id`), `thread.send` (modes `queue` and `steer`), `thread.steer` / `interrupt` / `delegate` / `respond`. Cards and approvals: `task.respond`, `provider.turn.approval.respond`. Runs: `workflow.start` / `cancel` / `resume`, `requirements.respond` / `cancel` / `route`, `devruns.respond` / `cancel`, `brain.run.start` / `respond` / `cancel`. Worktrees: `worktree.create` / `checkpoint` / `restore` / `integrate`. Messages: `peer.message.*`. Projects: the add-project methods, `project.rename` (new) and `project.remove` (§6.5, §12.3); project settings (§6.6). Later: `secret.provide` (Phase 6, §6.7), `handoff.receive` (Phase 7). |
| `local_only` | Never remote | Everything else, including the list in §9.4 |

- **Full** is the default for a paired computer.
- **Read-only** is a per-device toggle on the home, in Settings → Devices.
- Classes are one-way: the Mac can set the PC to read-only while the PC gives the Mac full use.

### 6.2 Approvals run on the home

- **Applied on the home.** An approval answered from a remote is applied through the home's governance, including always-escalate items. The approved action then runs on the home, with the home's credentials.
- **Both computers recorded.** The event records `device_id` (the sender) as well as the run's home.
- **One exception: `governance_change` cards.** These are requests to change the autonomy dial or governance, such as from `tamma dial`. They are answered only on the home; the remote shows them as "Approve this on Mac Studio". They change app-wide settings, which stay per computer (§6.6).
- **`peer_message` cards** (`PEER_GATE`) can be answered from any paired computer except the one that sent the message, so nobody approves their own message.
- **First answer wins.** A late answer gets a conflict that carries `resolved_on_device_id` and the label: "Already answered on Mac Studio".
- **Brain runs.**
  - The home owns the device-bound run token. A remote's answer travels to the home like any other command, and the home calls `/v1/workflows/respond` with `on_device_id`. Tokens never leave the home.
  - The home runs `brain.run.respond` one at a time per `(run_id, wait_id)`, so answers from two computers can't both reach Brain. The second gets the local conflict.

### 6.3 Files and diffs

- `diff.read` exists today.
- New `remote.file.tree {project_id, worktree_id?, dir?, cursor?}` and `remote.file.read {project_id, worktree_id?, path, offset?, length?}`.

**Paths** are relative to the project root or a worktree. They are refused when they hold:

- an empty part, `.` or `..`;
- a leading `/` or `\`, or a drive letter;
- a UNC prefix (`\\server`) or `\\?\`;
- `:` anywhere, which covers NTFS alternate data streams;
- a NUL or a control character.

**Opening:**

- The home walks from the root's open directory handle one part at a time with no-follow opens (`openat` + `O_NOFOLLOW` on Unix; `FILE_FLAG_OPEN_REPARSE_POINT` on Windows, refusing any reparse point, junctions included). A symlink or junction never leads outside.
- Only regular files are read. Devices, FIFOs and sockets are refused.

**Refused files:**

- anything `tamma-sensitive-paths` marks `secret` (`.env`, private keys, credential files): `REMOTE.SECRET_PATH`;
- everything under `.git/`, including `config`, `credentials` and hooks;
- `*.sqlite`, `*.db`, `*.log`.

**Limits:**

- Reads return pages of at most 512 KiB, under the 1 MiB frame cap.
- A tree call scans at most 2,000 directory entries and returns at most 500.

**Scrubbing:**

- Text replies (valid UTF-8) pass through `redact_known_tokens` before base64 and sealing. That is defence in depth against a key an agent printed. `redact()` is not used, because it also rewrites key names and would corrupt source files.
- Binary pages are not scrubbed.
- `diff.read` output gets the same scrubbing.

**OS folders** are never browse roots, never listed (§6.5) and never readable:

- macOS: `/System`, `/Library`, `/private`, `~/Library`;
- Windows: `C:\Windows`, `C:\Program Files*`, `%APPDATA%`, `%LOCALAPPDATA%`;
- Linux: `/proc`, `/sys`, `/dev`, `/etc`.

### 6.4 Owner offline

**Holdable methods.** Only these may be queued for a sleeping home:

- `orc.prompt`, `orc.steer`, `orc.chat`;
- `thread.send`;
- `task.respond`, `requirements.respond`, `devruns.respond`, `brain.run.respond`;
- `peer.message.*`.

Everything else is live-only. The live-only set includes `orc.stop`, `thread.interrupt`, `workflow.cancel`, `provider.turn.approval.respond`, `worktree.restore`, `worktree.integrate`, `secret.provide`, project add and remove, and settings. Stopping, approving an action, or rewriting a worktree hours later would surprise the person, so those need the home to be live.

**Expiry.**

- `expires_at = created_at + 24 h`. It is set on the remote when the person sends the command and sealed inside it.
- The home refuses an expired command even if the relay delivered it late.
- The relay's own 24-hour hold sits on top of this. It never extends the expiry.

**Outbox.**

- Queued commands live in the remote's `saqr.sqlite` `outbox` table (which exists today) and survive restarts.
- Each row holds: `command_id`, target `device_id`, method, params, `created_at`, `expires_at`, and a state: `queued`, `held`, `confirmed`, `expired`, `cancelled`, `conflict` or `unconfirmed`.
- Read methods are never queued.

**What the person sees** on each queued item:

- **Sends when Mac Studio is back**, with **Cancel** while it is still `queued` on this computer.
- **Waiting at the relay** once it is `held`. It can't be withdrawn from then on.
- **Done** when the home's receipt arrives.
- **Expired, not run.**
- **Already answered on …**: the home applied the normal revision and wait checks, and the command failed them.
- **Sent, not confirmed** when it was delivered but no receipt has come back yet. The remote reconciles with `command.status` on reconnect.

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
| Start without a project | `thread.create` with no `project_id`: a scratch thread on the target | `{}` |

**Where the steps run**

- #287 stays as it is: these steps run in the Desktop shell process (`apps/desktop/src-tauri/src/project_create.rs`), behind `AddProjectTarget`. For a remote target, the target's `tammad` must run them instead.
- So Phase 3's first step moves these into a shared crate that the daemon runs. The shell calls the same crate:
  - the name, URL and root rules;
  - the git hardening (no hooks, protocol allowlist, no prompts, cleaned environment);
  - `git init`, clone, progress and cancel.
- The projects-root setting moves into `tammad`'s config, and the shell reads it from there.
- #287's `AddProjectTarget` seam gets a second implementation, "a paired computer", which calls the remote methods in §12.3.
- The native folder dialog stays local-only.
- **One project coordinator.** Every add and remove on a computer, local or remote, goes through one serialised coordinator in `tammad`. It covers the project row, repository hygiene setup and the GitHub binding. Two adds of the same folder, or an add racing a remove, can't interleave.

**Removing a project from a remote**

- `project.remove` is `operate`, like adding. It removes the project from Tamma on its home, never from the disk. No remote method deletes files or folders.
- The `PROJECT.REGISTRATION.REMOVED` event records the sender's `device_id`.
- The home shows "Windows PC removed project api from Tamma". The folder stays where it was, so the project can be added again.
- Read-only computers can't remove projects.
- **Replay after removal.** Replaying an add's `request_id` after the project was removed returns the original receipt. It never adds the project again. The remote re-lists.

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
- Progress events (`project.clone.progress`: request id, #287's `ClonePhase` (`connecting`, `counting`, `compressing`, `receiving`, `resolving` or `checkout`) and a percentage only) are forwarded to the computer that asked.
- Limits: one clone at a time per remote device, two at once on a target from remotes. Either side can cancel.
- In-flight clones from a device are cancelled, and their folders removed, when that device is revoked or the target turns adding off.
- If git can't sign in on the target, the clone fails with #287's `GIT.AUTH`. The remote shows "Sign in with git on Mac Studio".

**What the target shows**

- A notification: "Windows PC added project api here".
- The project row records `added_from_device_id`, and the `PROJECT.REGISTRATION.RECORDED` event carries `device_id`.
- A setting, **Let other computers add projects here**, is on by default. When it is off, every add method answers `REMOTE.ADD_PROJECT_OFF`.
- Read-only computers can't add projects.

**Phones (Phase 8)**

- The phone apps get **Add project on <computer>**, from the project list of each paired computer.
- A phone is paired directly with each computer. It calls the same Saqr remote methods (§12.3) over its existing session, all live-only.
- The phone allowlist (`allowlist.rs`) gains these methods. Phones keep every other restriction.
- Phones can't use "Local folder" outside the browse roots either.

### 6.6 Project settings from a remote

Project settings are `operate`, as in T3 Code. They are recorded with the sending computer's `device_id` like any other command.

**A closed allowlist,** not a denylist. A remote may write exactly these three keys:

| Key | Through |
|---|---|
| `project.test_command` | `project.test_command`, or `config.set_local` / `config.reset_section` on that exact key |
| `project.lint_command` | `project.lint_command`, or the same config calls on that exact key |
| `project.jev_reasoning` | `project.jev_reasoning.set`, or the same config calls on that exact key |

The rules for those config calls:

- **Runtime scope only.** `scope` must be `runtime`. With no scope, `config.set_local` writes the repository's own `<repo>/.tamma/local.toml`, which is refused.
- **Exact leaf only.** `path` must be exactly one of the three keys. Parent or root table writes (`project`, `config`, the empty path) are refused, and so are other sections, for example `config.studio`, which can write autonomy.
- **Project by id.** A remote names the project by `project_id`, and the home resolves it to its own folder. A `repo_path` sent by a remote is refused, so a remote can't write settings for a folder that isn't one of the home's projects.

**Test and lint commands run arbitrary programs.** They are argv lists that the home runs with the project's permissions. Setting them is the same power as starting work, which is why they are `operate`: Full remotes only, never read-only ones.

**Everything else stays per computer** and is `local_only`:

- the autonomy dial;
- providers, roles, routing and budgets;
- prompts;
- `decisions`, `mcp`, `chains`, `connectors` and `agents`;
- governance and `remote.*`.

**Visibility on the home.** The project's settings page shows "Changed from Windows PC" next to the value.

### 6.7 Credentials typed on a remote (Phase 6)

Sometimes a run on the home needs a credential, for example a provider key or a secret the project's tools ask for. Safe secret requests come from #125.

- **Before Phase 6:** the remote shows the card as **Needs you on Mac Studio**, and the credential is entered on the home.
- **From Phase 6:** it can be typed on the remote, as follows.

1. **The home asks.** It creates a secret request with:
   - a `request_id`;
   - a `target_kind`, which says where the value will be stored (a keychain item on the home) and is never a value;
   - an expiry of 10 minutes;
   - a one-time X25519 key pair.

   The private half lives **in memory only**. If the home restarts, the request is closed and asked again.

   The card the remote receives carries `{request_id, label, target_kind, home_public, expires_at_ms}`.
2. **The remote seals it.** The person types the value into a password field. The webview hands it once to the local `tammad`, which encrypts it straight away. The scheme:
   - an ephemeral X25519 key on the remote, and `shared = X25519(eph_priv, home_public)`;
   - `key = HKDF-SHA256(shared, salt = eph_public ‖ home_public, info = "tamma-secret/v1")`;
   - XChaCha20-Poly1305 with a random 24-byte nonce;
   - associated data `"tamma-secret/v1" ‖ request_id ‖ remote device_id ‖ target_kind`.

   It sends `{eph_public, nonce, ciphertext}`, then zeroes the plaintext.
3. **The remote sends it.** `secret.provide {request_id, sealed}` goes over the Noise session, so it is encrypted twice.
   - It is live-only and never queued or held. If the home is offline, the remote refuses and keeps nothing.
4. **The home checks and stores it.**
   - The `device_id` in the associated data must equal the session's device id, and `request_id` and `target_kind` must match the open request.
   - The home decrypts, deletes the one-time key, writes the value only to its OS keychain, and zeroes the buffer.
   - It records `SECRET.PROVIDED {request_id, target_kind, device_id}`, with no value.
   - The request is single use. A second `secret.provide` for the same id gets `SECRET.REQUEST_CLOSED`.
5. **Size.** Values are capped at 1,280 characters on every platform. That is Windows Credential Manager's limit (`CRED_MAX_CREDENTIAL_BLOB_SIZE` is 2,560 bytes of UTF-16). Longer values get `SECRET.TOO_LONG`.

**The value is never kept or logged on either side:**

- It is not in drafts, the cache, events, receipts or crash reports.
- `secret.provide` params are never written by the IPC router or by tracing, at any level. The router's method-level logging skips this method's params by name.
- `REMOTE.COMMAND.ACCEPTED` holds only `param_keys`, and the receipt result is `{stored: true}`.

The general `provider.account.credential.set` / `env.set` methods stay `local_only`. A remote can only answer a request the home made.

## 7. Transports and pairing

### 7.1 Pairing by code: a password-authenticated handshake

**Why a PAKE.** A 10-character code (50 bits) is too short to protect a key exchange that an attacker can try offline. The current SAS is only 20 bits, and only the initiator picks its nonce (`derive_sas` in `sas.rs`). So the code is never used as a key directly. It is the password of a PAKE (SPAKE2, from the RustCrypto `spake2` crate), which gives an attacker one online guess per attempt and nothing to test offline.

**The flow:**

1. **On the home:** **Settings → Devices → Add a computer → Show a code.**
   - The home turns on the LAN listener for 5 minutes if it is off.
   - It shows `TM-XXXXX-XXXXX`: 10 Crockford characters (50 bits) after a fixed `TM-` prefix. The prefix lets log scrubbing match the shape with no false positives (§7.4).
   - While the code is shown, the mDNS record carries `pair=1` and nothing derived from the code.
2. **On the other computer:** **Add a computer → Enter a code.** It browses mDNS `_tamma-saqr._tcp` and tries the computers advertising `pair=1`, at most 8.
3. **PAKE.**
   - Both sides run SPAKE2 with `password = HKDF-SHA256(code, info = "tamma-pair/pake/v1")` and identities `"tamma-pair/initiator"` and `"tamma-pair/responder"`. The result is the key `K`.
   - A wrong code, or a different computer, fails here and counts one attempt. The home allows 5 attempts per code, then retires it (as `maxPairingAttemptsPerIntent` does today).
4. **Noise XXpsk3.**
   - The two computers run Noise `XXpsk3` with `psk = HKDF-SHA256(K, info = "tamma-pair/psk/v1")`.
   - Inside it, each side sends its static Noise key, its signing public key, its `brain_device_id`, its label, its platform, its relay handle and a fresh 32-byte contribution.
   - Neither side can finish without `K`.
5. **SAS.**
   - The code is computed from the final Noise **handshake hash**. That hash covers both sides' ephemeral keys and both contributions, so neither side alone picks it.
   - Both screens show it next to the other computer's label. It is a check on top of the PAKE, not the only guard.
6. **Approval on both screens.** The person approves on **both**, and either side can reject. The pairing completes only when both approvals have crossed the channel as signed `pair.confirm` messages.
7. **Storing.** Each side writes the symmetric row below, and pairing is done in both directions.

**What each side stores** (one row per paired computer, both directions):

| Field | Meaning |
|---|---|
| `device_id` (Saqr handle), `brain_device_id`, `label`, `platform` | Who the other computer is |
| `remote_host_id`, `remote_signing_public`, `remote_noise_public` | Pins of the other computer's host keys, used to open and verify sessions to it |
| `relay_handle` | The other computer's relay mailbox |
| `local_device_keys` | This side's device signing and Noise keys for talking to that computer, wrapped under the keychain root |
| `envelope_secret` + `envelope_epoch` | Shared secret for held envelopes, wrapped |
| `access` (`full` / `read_only`), `generation`, `status`, `paired_at` | What that computer may do here |

**Rules:**

- **No seat needed.** The PAKE plus approval on both screens is the trust root.
- If both computers are signed in to Tamma AI and the accounts differ, pairing is refused.
- The `owner_subject` requirement that desktop peers have today (`SIGN_IN_REQUIRED` / `PEER_OWNER_MISMATCH` in `Saqr::commit`) is lifted for pairs where either side has no account. It stays when both are signed in.
- The code is single use. It expires after 5 minutes or 5 failed attempts.

**LAN listener peer filter.** The listener closes every connection unless the peer address is one of:

- loopback;
- RFC 1918 (10/8, 172.16/12, 192.168/16) or IPv6 ULA (fc00::/7), plus link-local;
- CGNAT 100.64/10, which covers Tailscale.

This is a T3-style filter. Today the listener binds `0.0.0.0:47321` and accepts any peer (§14).

### 7.2 Tailscale

This follows T3's `packages/tailscale`, re-implemented in Rust.

- When the `tailscale` CLI is present and running, `tammad` reads `tailscale status --json`. It takes this computer's tailnet IPv4 (100.64.0.0/10), its MagicDNS name, and online peers.
- The LAN listener's peer filter accepts the tailnet range. Learned routes include tailnet addresses, so a pair made at home keeps working from a café over the tailnet.
- **Pairing over Tailscale:** the same PAKE flow. When mDNS finds nothing, the other computer probes its online tailnet peers on port 47321. It checks at most 32 peers, 2 seconds each, for an unauthenticated `pair=1` answer, and tries the PAKE with at most 8 of them.
- Tailscale is a route only. It grants no authority.

### 7.3 The Tamma AI gateway: address book and encrypted relay

With a seat:

- **Address book.** Each computer publishes its public pins and its label to `brain.tamma.dev`. Every computer of the seat can list them (`/v1/devices/list`).
  - It shows your computers and whether they're online.
  - It pairs nothing by itself, and it is metadata only.
- **Relay.** The existing Saqr relay Worker moves behind the gateway at `wss://brain.tamma.dev/v1/relay/hosts/{handle}/connect`. The Brain edge router forwards to it through a service binding.
  - Admission adds a seat device proof, so only computers of the same seat can reach each other's mailbox.
  - The Worker still sees only routing headers, and the opacity gate stays.
  - It is the last route in each list.
- **Pairing across networks.** When the computers can't see each other, the same code is used through the gateway:
  - The home uploads `lookup = HKDF-SHA256(code, info = "tamma-pair/lookup/v1")` and a **sealed bundle**: its host id, pins, relay handle and a relay pairing handle, all encrypted with XChaCha20-Poly1305 under `HKDF-SHA256(code, info = "tamma-pair/bundle/v1")`, with associated data `lookup`. The gateway can't read or swap any field without failing the tag.
  - The other computer redeems `lookup`; only devices of the same seat get an answer. It opens the bundle, connects through the relay pairing handle, and runs the same PAKE + Noise `XXpsk3` + SAS + approval on both screens.
  - A malicious gateway can deny service, but it can't learn the code or complete a pairing.
- **Revoke from anywhere.** `/v1/devices/revoke` (existing) marks a computer revoked. The other computers apply a local revoke at once on the relay `device_revoked` message, and also on start and every 5 minutes.

### 7.4 The pairing code is never logged or put in chat

- It appears only on the home's screen. It is typed only into the other computer's Tamma dialog, a password-style field that isn't saved in drafts.
- It is never in a URL, a log line, an event, or an MCP tool. No agent can read or create one: `computers.pair.*` needs a person's Desktop session (§4.1).
- **Backstop.** Log redaction replaces anything matching `TM-[0-9A-HJKMNP-TV-Z]{5}-[0-9A-HJKMNP-TV-Z]{5}`. The prefix keeps it from hitting ordinary text.
- The gateway gets only the HKDF lookup and a sealed bundle.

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
   - its keys match the stored pins.
2. **Each command.** Every command record is sealed in the Noise session and carries:
   - the method, params, a UUIDv7 `command_id` and the device generation;
   - a DPoP proof as the code builds it today:
     - `htm: POST`;
     - `htu` = the home's fixed `…/<host_id>/rpc` URL;
     - `iat`, accepted up to 60 s old plus a small future skew (`dpop_max_age_ms`);
     - a unique `jti`;
     - `nonce` = the session's binding nonce;
     - `ath` = a hash of the Noise handshake hash.

   The proof binds the device key to **this session**. The method and command id are bound by the Noise record's AEAD, not by the proof. This design keeps that split.
3. **Before dispatch,** `Saqr::commit` loads the device row and branches by `device_kind` (§6.1). For a computer it re-checks:
   - admission and generation;
   - the method's remote class;
   - the read-only flag.

   A failure refuses the command with a stable code and runs nothing.
4. **Lock scope.** `commit` does its checks and claims the receipt under the `saqr.sqlite` lock, then **releases it before `executor.execute()`**. An in-flight table keyed by `(device_id, command_id)` makes a concurrent duplicate wait for the first result. A slow command can no longer block revoke, other sessions or pairing. Today the lock is held across execute (§14).
5. **Relay admission** (seat proof plus Saqr routing proof) only lets a frame reach the mailbox. It never authorises a command. As in T3, a relay credential is never a login.

### 9.2 Replay protection

- **Noise transport nonces:** a replayed record fails decryption.
- **DPoP:** the `jti` goes into a bounded per-device replay cache that fails closed when full, and `iat` must be within 60 s (the relay's routing proofs allow 5 minutes and keep `maxJtiEntries` 4096).
- **Receipts:**
  - At most one execution per `(device, command_id)`.
  - The Saqr `receipts` table gains `request_digest` (SHA-256 of method + canonical params).
  - The same id with the same digest returns the stored receipt with `duplicate: true`. The same id with a different digest is refused with `COMMAND.ID_REUSED`. Today a different body silently gets the first receipt (§14).
- **Held frames:** each carries `expires_at = created_at + 24 h` (§6.4), a `(deviceId, dedupeKey)` dedupe, and the device generation. All three are checked again on delivery.

### 9.3 Revoke

**On the home:** Settings → Devices → a computer → **Revoke**. This runs `device.revoke`, which already:

- bumps the generation;
- deletes the envelope keys;
- drops the in-memory sessions;
- forgets replay state.

Two additions make it immediate:

- **Live sockets close at once.** Each LAN and relay socket task holds a cancel token keyed by device id. Revoke fires it, and the socket closes with `DEVICE.REVOKED`. Today a revoked device's open socket stays up until its next frame fails (§14).
- **The relay is told at once.** The relay connector pushes `allowlist.revoke` for the device immediately, instead of leaving it in the returned purge plan for a later sync.

After revoke, frames held for that computer can no longer be opened. In-flight remote clones from it are cancelled and cleaned up (§6.5).

**Other paths:**

- **From the remote side:** **Forget this computer** deletes the local pairing keys and cache, and sends `peer.unpair` so the home revokes too. `peer.unpair` is in class `any`, so it works for read-only computers.
- **From any computer of the seat:** `/v1/devices/revoke` (§7.3).
- **Read-only** is a softer step: it takes effect on the next command, with no re-pairing.

### 9.4 What a remote can never do

These are `local_only` whatever the device's setting. Anything not in the §6.1 table is `local_only` too; this list names the dangerous ones explicitly.

- **Terminals and raw execution:**
  - `pty.*`, `terminal.*`, `shell.*`, `tty.*`, `command.submit`;
  - `provider.account.login.terminal`;
  - `provider.turn.run` / `start` (a raw provider turn outside a thread);
  - `provider.detect` (runs a caller-named binary).

  A remote terminal would need its own design and an explicit per-computer opt-in, off by default.
- **Driving the machine:** `computer_use.*`, `browser.*`, `device.session.*`, `xcode.*`.
- **Agent plumbing:** `orc.agent.*` and `orc.tool.*`, which are agent-side callbacks, not person actions.
- **Secrets and accounts:**
  - `provider.account.*` changes, credentials, env values, sign-in, and `provider.account.agy.update`;
  - `provider.signins.detect`;
  - the seat and Tamma AI sign-in;
  - `decision.key.*` and the provider keychain items;
  - secret files (§6.3).

  The one exception is answering a home's own secret request through `secret.provide` (§6.7).
- **Connectors:** `connector.account.bind` / `remove`, and raw `connector.account.resources`. Remotes get only the reduced repository list in `project.repos.list`.
- **App-wide settings:**
  - the autonomy dial;
  - `provider.*` writes, including roles, routing and budgets;
  - `config.prompt_*`;
  - `governance.*` writes;
  - any `config.*` write outside the three project keys (§6.6).

  `governance_change` cards are answered at the home only (§6.2).
- **Devices:** pairing, approving or revoking other devices, and `remote.config.set`.
- **Projects:**
  - deleting anything on disk (removing a project from Tamma is allowed, §6.5);
  - browsing outside browse roots;
  - paths outside project roots and worktrees;
  - `repo.hygiene.proposal`;
  - `import.legacy_v1`.
- **Maintenance:**
  - `daemon.shutdown`, `daemon.heal`;
  - `events.replay`;
  - backups and restore;
  - daemon update and restart.

### 9.5 How secrets stay on the home

- Work runs on the home with the home's provider accounts, keychain and environment. A remote command names *what* to do, never *with which credentials*.
- No method returns a token, key, credential or env value. Secret files are refused.
- Replies are token-scrubbed before sealing (§6.3).
- Secret requests are shown on remotes as "Needs you on Mac Studio" until Phase 6. From Phase 6, they can be answered from a remote (§6.7): sealed to a one-time key of the home, stored only in the home's keychain, and never kept or logged on the remote.
- The gateway and the relay see no content, tokens or keys. The pairing material they hold is public: bundles and fingerprints. The invitation travels sealed.

### 9.6 Storage and logs

- **Secrets only in the OS keychain.**
  - New secrets go there from the start: in-flight pairing state, and each paired computer's envelope keys under a keychain-wrapped root.
  - The existing file secrets moved too: `session.dat`, `device.key` and `saqr.key`. The pattern is the one `provider_keychain.rs` uses: a keychain item scoped by a hash of the state root, with the file migrated once and deleted. The seat sign-in and the Brain device key are in `crates/tammad/src/brain_keychain.rs` (service `app.tamma.desktop.brain`, through `tamma_brain_client::SeatVault`); a locked keychain fails closed with `DECISION.KEYCHAIN_UNAVAILABLE`, and a rotated device archives only its public `device.json`.
  - `saqr.key` is loaded **eagerly** at daemon start (§13, P-a). A locked or missing keychain turns remote features off; it never falls back to a file.
- **No emails or paths in events or logs.**
  - `redact.rs` gains email and home-path replacement on every log line.
  - Remote-command events record method, `param_keys`, ids and computer ids only (existing pattern), never params.
  - A debug-build check fails any event payload that holds an absolute path or an email.
  - `secret.provide` params are never logged by the IPC router or tracing (§6.7).
  - Log redaction also replaces pairing codes (§7.4).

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
- **Counter writes.** The relay's Durable Object updates SQLite counters as frames pass (`flushCounters` in `host-do.ts`).
  - At about one row write per frame, a heavy computer (20,000 frames a day) writes about 600,000 rows a month. That is about US$0.60 a month at list price for SQLite rows written.
  - Phase 4 batches `flushCounters`: once per 30 seconds or per 100 frames, whichever comes first.
- **Active tail.** A Durable Object stays active for roughly 10 seconds after each message.
  - A remote that stays subscribed to a busy home can keep it awake most of a working day: about 3,700 GB-s for 8 hours, or roughly US$1.40 a month at list price.
  - Pausing idle streams (§4.3) avoids most of this. It is a Phase 4 task for the relay path.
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
{ "lookup": "<b64url 32 bytes>",                // HKDF(code, "tamma-pair/lookup/v1"); never the code
  "sealed_bundle": { "nonce": "<b64url 24 bytes>",
                     "ciphertext": "<b64url>" },  // XChaCha20-Poly1305 under HKDF(code, "tamma-pair/bundle/v1"),
                                                   // AAD = lookup. Inside: host_id, device_id, signing and
                                                   // noise fingerprints, relay_handle, relay pairing handle.
  "expires_in_ms": 300000 }                     // ≤ 300000
// → 201 { "pairing_id": "…", "expires_at_ms": 0 }

// POST /v1/pairing/redeem          (the other computer; same seat only)
{ "lookup": "<b64url 32 bytes>" }
// → 200 { "pairing_id": "…", "sealed_bundle": { …as above… }, "expires_at_ms": 0 }
// → 404 "pairing_not_found"    (unknown, expired, used, or another seat's: one answer for all)
// → 429 "pairing_rate_limited" (more than 5 redeems per seat per 5 min)
// Deleted on the first successful redeem. Neither lookup nor sealed_bundle is logged.
// Pairing itself then runs PAKE + Noise XXpsk3 over the relay pairing handle (§7.1, §7.3).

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

**Brain attribution** (Phase 2)

```jsonc
// POST /v1/workflows/respond and /v1/workflows/cancel   (existing; one optional field)
{ …, "on_device_id": "dev-…" }    // the computer where the person clicked; must be an active device
                                  // of the seat, else 400 "bad_on_device". Defaults to the caller.
// POST /v1/workflows/events                               (existing; each event gains)
{ "device_id": "dev-…", "on_device_id": "dev-…"? }
```

**Hand-off** (Phase 7)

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
// Phase 2: every signed call (start, next-step, respond, cancel, events) may carry in "caller":
{ "caller": { …, "device_id": "dev-…", "on_device_id": "dev-…"? } }
// Stored on the run's events; returned in events as device_id / on_device_id.
// respond on a wait already answered → 409 "wait_answered" (a 409 today; this gives it a code).

// Phase 7: instance state gains owner_device_id (initially run_context.device_id) and owner_epoch (1).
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
| *(any method)* | Optional `computer_id`. When it names a paired computer, the call is sent there if its remote class allows it. Otherwise it fails with `REMOTE.METHOD_FORBIDDEN` / `REMOTE.READ_ONLY` / `REMOTE.OFFLINE`. It needs a person's Desktop session, never an agent descendant (§4.1). |
| `computers.list` | `{}` → `{computers:[{device_id, label, platform, kind: this\|paired\|seat_unpaired, access: full\|read_only, state: connected\|connecting\|offline, route: lan\|tailscale\|relay\|null, last_seen_at_ms}]}` |
| `computers.pair.show_code` | `{}` → `{pairing_id, code, expires_at_ms}`. The code goes to the UI only and is never logged. |
| `computers.pair.enter_code` | `{code}` → `{pairing_id, remote_label, sas}` |
| `computers.pair.approve` / `.reject` | `{pairing_id, sas}` → `{device_id, access}`, or `{rejected:true}` |
| `computers.access.set` | `{device_id, access: full\|read_only}` → `{access}` (home side) |
| `computers.revoke` / `computers.forget` | `{device_id}` → `{revoked:true}` / `{forgotten:true}` |
| `computers.label.set` | `{device_id?, label}` → `{label}` |
| `events.subscribe` | Gains `computer_id`. Pages are tagged with it. |
| `handoff.offer` / `.status` / `.cancel` (Phase 7) | `{thread_id, to_device_id}` → `{handoff_id, state}` |

**Saqr remote surface** (computer → computer): the remote-class table in §6.1, plus:

| Method | Class | Delivery |
|---|---|---|
| `remote.file.tree {project_id, worktree_id?, dir?, cursor?}` → `{entries:[{name, kind, size}], next_cursor}` | read | live |
| `remote.file.read {project_id, worktree_id?, path, offset?, length?}` → `{bytes_b64, size, eof}` | read | live |
| `project.list {}` → `{projects:[{project_id, name, repo_identity}]}` | read | live |
| `peer.unpair {}` → `{ok}` | operate (any paired computer) | live |
| `secret.provide {request_id, sealed: {eph_public, nonce, ciphertext}}` → `{stored: true}` | operate | live only, never queued or held (Phase 6) |
| The holdable methods in §6.4 | operate | live, or queued and held until `created_at + 24 h` |
| Every other `operate` method | operate | live only |
| `handoff.receive {bundle}` → `{ack}` | operate | live (Phase 7) |

**Add a project on another computer** (Phase 3). Computers call these as `computer_id`-targeted IPC. From Phase 8, phones call them directly over their Saqr session. All are `operate`, live-only, never held, and refused for read-only computers and when the target has **Let other computers add projects here** off (`REMOTE.ADD_PROJECT_OFF`).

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
// project.rename { project_id, name }                       → { "name": "…" }      // new; Tamma's label, not the folder

// project.repos.list { account_id, query?, cursor? }
// → { "repos": [ { "repo_id": "…", "full_name": "org/api", "private": true, "updated_at_ms": 0 } ],
//     "next_cursor": "…" | null }                            // ≤ 50 per page, from the target's connector

// project.clone.preview { source, name? }                   → { "display_path": "~/Projects/api", "name": "api" }   // #287 previewClone
// project.clone { request_id, source: { "kind": "account", "account_id": "…", "repo_id": "…" }
//                                   | { "kind": "url", "url": "https://…" }, name? }
// → { "request_id": "…", "display_path": "~/Projects/api" }  // then events on the sender's subscription:
//   project.clone.progress { request_id, phase: "connecting"|"counting"|"compressing"|"receiving"|"resolving"|"checkout", percent? }
//   project.clone.done     { request_id, project_id }
//   project.clone.failed   { request_id, code }
// project.clone.cancel { request_id }                        → { "cancelled": true }
// project.remove { project_id }                             → { "removed": true }   // from Tamma only; the folder stays
```

`request_id` is a UUIDv7. A repeat with the same id returns the first result.

Errors (stable codes, never git output):

- #287's codes, unchanged: `PROJECT.NAME_*`, `PROJECT.EXISTS`, `PROJECT.URL_*`, `PROJECT.ROOT_*`, `PROJECT.PATH_*`, `PROJECT.REQUEST_INVALID`, `GIT.AUTH`, `GIT.NETWORK`, `GIT.NOT_FOUND`, `GIT.REPO_NOT_FOUND`, `GIT.INIT_FAILED`, `GIT.CLONE_FAILED`, `GIT.CLONE_CANCELLED`, `GIT.CLONE_TIMEOUT`;
- new for remotes: `PROJECT.PATH_OUTSIDE_ROOT`, `PROJECT.CLONE_BUSY`, `REMOTE.ADD_PROJECT_OFF`, `REMOTE.READ_ONLY`.

## 13. Phases

One PR per step, each with tests. Each phase is usable on its own. Bugs in existing code (§14) are fixed as their own PRs, outside these phases.

**Prerequisites, and whether they block Phase 1:**

| Step | Blocks Phase 1? | Why |
|---|---|---|
| P-a. `saqr.key` into the keychain, loaded **eagerly** at daemon start | **Yes** | It guards every remote session, and Phase 1 widens what a session can do. If the keychain is locked or unavailable, remote features stay off and Settings → Devices says "Unlock your keychain to use your other computers". A daemon started before login, with no keychain session (a headless start), runs with remotes off until the keychain opens. It never falls back to a file. |
| P-b. Email, home-path and `TM-` code scrubbing in logs, plus the event-payload check | **Yes** | Phase 1 adds remote commands, labels and codes that pass through the logs. |
| P-c. `session.dat` and `device.key` into the keychain | No. It must land before Phase 4. | Phases 1 to 3 don't need a seat. The gateway relay and address book do. |

**Phases:**

| Phase | What the person gets | Desktop | Gateway | Cells |
|---|---|---|---|---|
| **1. Pair on LAN and chat remotely** | Pair two computers on the same network with a code, approved on both screens. Each sees the other's projects, opens their threads and chats in them. Commands run on the home and record the sending computer. Revoke. | Yes | – | – |
| **2. Full remote use** | Answer cards, approve, see diffs and files, start and cancel work, change project settings, follow and answer Brain runs on the home, the read-only toggle, queued commands for a sleeping home | Yes | `on_device_id` | `device_id`, `on_device_id` on events |
| **3. Add and remove projects on other computers** | From any paired computer: browse the target's allowed folders, create a new project, clone from GitHub/GitLab or a Git URL, or remove a project from Tamma | Yes | – | – |
| **4. Away from home** | Address book, pairing across networks, encrypted relay through the gateway, revoke from anywhere, the relay cost work in §11 | Yes | Yes | – |
| **5. Tailscale** | Tailnet routes, learned routes, background route upgrade | Yes | – | – |
| **6. Credentials typed on a remote** | §6.7, after #125 | Yes | – | – |
| **7. Hand-off** | Move a thread to another computer that has the project (git remote required) | Yes | Yes | Yes |
| **8. Phones** | The phone apps use the same model, including **Add project on <computer>** | Yes (+ iOS/Android) | – | – |

Phases 4 and 5 are independent and can swap order.

**Phase 1 steps** (after P-a and P-b), kept small:

1. **Symmetric pairing by code on LAN.**
   - SPAKE2 → Noise `XXpsk3`, SAS from the handshake hash, `pair.confirm` from both screens.
   - The symmetric row in §7.1, written on both sides.
   - mDNS `pair=1` and the `TM-` code.
   - The LAN listener peer filter.
   - The seatless rule, and refusing mismatched signed-in accounts.
   - Settings → Devices UI to show and enter a code.
   - Tests: two daemons pair over loopback; wrong code (one attempt used, no offline test possible); expiry; 5-attempt limit; one side rejects; a public peer address refused; the code never appears in logs.
2. **Computer id and attribution.**
   - `device_id` exposed on its own.
   - Migration `0006` and `NewEvent.device_id`.
   - `origin_device_id` threaded through the workflows, threads and connectors outboxes.
   - The answered fields from §5.2.
   - `computer_name()` removed from `device.list` and `peer_connect`.
   - Tests: every local and remote command path stamps; a sender-supplied field can't spoof it; outbox drains keep the id.
3. **Dispatch by device kind and remote classes (read and chat only).**
   - `frame()` / `envelope_ingest()` load the device first.
   - `Purpose::DesktopRemote`.
   - The class table with the `any` and `read` rows, plus `orc.chat` / `thread.send` / `thread.create` from `operate`.
   - `project.list`.
   - The agent guard from §4.1.
   - `Saqr::commit` releases its lock before execute.
   - Receipt `request_digest`.
   - Tests:
     - every method against every class;
     - terminal, secret and agent methods stay refused;
     - phones still get only their allowlist;
     - an agent-descendant process is refused `computer_id`;
     - a slow command doesn't block revoke;
     - a reused command id with a new body is refused.
4. **Connection supervisor and computer-targeted IPC.**
   - One supervisor per paired computer (LAN route).
   - `computer_id` through `daemon_ops.rs` and `daemon_link.rs`.
   - Invalidate-then-fetch events with subjects, and idle pause.
   - The display cache.
   - Tests: forwarding, reconnect with the same `command_id`, snapshot after a gap, offline state, cache never overwriting live data.
5. **Remote projects, threads and chat in the UI.**
   - The sidebar grouped by computer, remote thread view, chat composer.
   - "Sent from …" labels.
   - Tests: Vitest for the projection keyed by computer; an end-to-end chat from one daemon into the other's project, attributed on both.
6. **Revoke.**
   - Settings → Devices **Revoke**, and **Forget** on the remote side.
   - Immediate socket close and relay `allowlist.revoke` push.
   - Tests: revoke closes a live LAN socket at once; a forgotten pair revokes on the home.

**Phase 3 steps** (after #287 merges unchanged):

1. **Shared project-create crate.**
   - Move #287's rules, git hardening, New project's plain folder, clone with its `ClonePhase` progress (`connecting`, `counting`, `compressing`, `receiving`, `resolving`, `checkout`), preview (`previewClone`), cancel and error codes out of `project_create.rs` into a shared crate that `tammad` runs and the shell calls.
   - Move the projects root into `tammad`'s config.
   - Tests: #287's tests move with the code and pass unchanged; the shell still works.
2. **Browse roots and `project.browse`.**
   - The target's setting and list of browsable folders.
   - Listing that is folder-only, paged, confined to the root and capped per call.
   - Tests: `..`, absolute paths, drive letters, UNC and `\\?\` paths, `:` names, and symlinks or junctions out of the root are refused; dot-folders, OS folders, `TAMMA_HOME` and secret paths are left out; paging; the scan cap; the rate limit.
3. **Remote add and remove.**
   - The methods in §12.3, run through the one project coordinator.
   - Clone progress forwarded to the sender.
   - `added_from_device_id` / `removed_from_device_id`, and the target notification.
   - **Let other computers add projects here.**
   - Clones cancelled on revoke or when the setting is turned off.
   - Tests: an end-to-end add of each kind and a remove from one daemon to another; an add racing a remove; the setting turned off mid-clone; read-only refused; the clone limits; a replay after removal; no URL or path in logs or events.
4. **Desktop dialog.**
   - The Computer selector and the paired-computer `AddProjectTarget`.
   - Tests: Vitest for each option against a remote target, and for errors shown in English and Arabic.

The phone screens for adding projects are in Phase 8.

## 14. Bugs in existing code

These exist today, independent of this design. Each can be filed and fixed on its own.

| Bug | Where | Fix |
|---|---|---|
| The LAN listener binds `0.0.0.0:47321` and accepts any peer address, public ones included | `crates/tammad/src/ipc/gateway/mod.rs` (`TcpListener::bind`, the `accept` loop) | Close connections from anything but loopback, RFC 1918 / ULA / link-local and 100.64/10 (§7.1) |
| `Saqr::commit` holds the `saqr.sqlite` connection lock across `executor.execute()`, so a slow remote command blocks revoke, pairing and every other session | `crates/tamma-saqr/src/service.rs` (`commit`) | Release before execute, with an in-flight table (§9.1) |
| Saqr receipts have no request digest. A reused `command_id` with a different body silently returns the first receipt. | `crates/tamma-saqr/src/store.rs` (`receipts`), `service.rs` | Add `request_digest`; refuse a mismatch (§9.2) |
| Revoke drops the in-memory session but leaves an open LAN or relay socket up until its next frame. The relay `allowlist.revoke` is only returned in a purge plan. | `crates/tamma-saqr/src/service.rs` (revoke), `gateway/` | Cancel token per socket; push `allowlist.revoke` at once (§9.3) |
| ~~The OS computer name is sent to paired devices (`hostName` in `device.list`, and the label in `peer_connect`)~~ Fixed (#294) | `crates/tamma-saqr/src/util.rs` (`host_label`), `service.rs`, `crates/tammad/src/ipc/saqr.rs` | The person's `remote.host_label`, else "This computer" |
| Respond paths record `answered_by: "person"` with no computer, and thread approvals record no `answered_by` at all | `tamma-workflows` requirements and devruns drivers, `tamma-threads` approvals | §5.2 |
| `devruns_resume` never calls `/workflows/active`, so server-side dev runs aren't reconciled after a restart | `crates/tamma-workflows/src/devruns/driver.rs` | Call it, as `requirements_resume` does |
| Log redaction doesn't remove emails or home-folder paths | `crates/tamma-core/src/redact.rs` | P-b |

## 15. Rules check

| Rule | Where it holds |
|---|---|
| No tokens, keys or file contents leave a computer unless the owner turns that on | Tokens and keys never leave (§9.5). File contents leave only to computers the person paired, which is the explicit opt-in. The pairing screen says so: "This computer will be able to see and use your projects here, including files and diffs. It can't see your secrets." Secret files are refused. A credential typed on a remote (Phase 6) goes only to the home that asked for it, sealed to a one-time key, and is kept only in the home's keychain. The gateway sees none of it. |
| The pairing code is never pasted into chat and never logged | §7.4 |
| Every action records which computer did it | §5.2 |
| Simple conflicts | §8: the home wins, first answer wins, the server wins, last writer wins |
| No emails or paths in events or logs; secrets only in the keychain | §9.6, P-a to P-c |

## 16. T3 Code: what we took and what differs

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

## 17. Open product questions

None. The owner answered every question raised in this review: sync without a seat, default access, approvals, hand-off, offline answers, settings, device limits, adding and removing projects on another computer, and credentials from a remote.
