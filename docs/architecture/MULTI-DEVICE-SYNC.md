# Multi-device sync

**Status:** Proposed design. No code yet. Phase 1 starts only after this doc is reviewed and merged.
**Not on the v0.1.26 release path.**

One person uses Tamma Desktop on several computers: Mac and Windows now, phones later. On any of them they should be able to:

- see the same threads, projects, workflow runs, cards and approvals;
- answer a card or approve an action on one computer while the run is on another;
- hand a thread off to another computer;
- optionally drive another computer's daemon remotely.

T3 Code solves a similar problem. Its design (environments, pairing grants, scoped sessions, saved routes and textual context handoffs) was read for reference only. No T3 code is copied. Section 12 lists what we took from it and what we did differently.

## 1. Summary

1. **Each computer owns its own work.** A thread, its runs, its cards and its worktree live on the computer that runs them. That computer is the only writer. Nothing is merged.
2. **Other computers see a mirror.** They read it over the existing end-to-end encrypted Saqr channel (LAN or relay). They change things by sending commands to the owner. Mirrors are read-only, and the owner's copy always wins.
3. **Tamma AI is the address book, not the store.** With a seat, the TammaBrain gateway lists the person's computers, helps pair them with a short code, and lists the Brain runs it already knows about. It never receives thread content, file contents, tokens or keys.
4. **Every action records which computer did it,** with one id per computer: the `dev-…` id from `device.json`.
5. **Hand-off moves ownership.** Code moves through the person's own git remote. The thread record moves over the encrypted channel. A Brain run moves through a gateway transfer, and no run token is copied.
6. **Remote control reuses the phone allowlist,** widened per paired computer only when the owner says so. There is never a remote terminal.

## 2. What already exists

Most of the plumbing is built. This design mostly widens what paired computers may do and adds a directory.

| Piece | Where | What it gives us |
|---|---|---|
| Saqr host identity | `crates/tamma-saqr/src/keys.rs` | Ed25519 signing key plus X25519 Noise key per computer, with a logical host id |
| Phone pairing | `crates/tamma-saqr/src/service.rs` (`device.pair.*`), [MOBILE-REMOTE-AND-E2EE-RELAY.md](./MOBILE-REMOTE-AND-E2EE-RELAY.md) | Single-use invitation (5 min), 4-character SAS, local-only approval, revocation with generation fences |
| Computer pairing (#127) | `crates/tammad/src/ipc/saqr.rs` (`device.peer.connect` / `device.peer.complete`), Settings → Devices → **Add another computer** | Desktop-to-desktop pairing by pasting a `tamma://pair` link. SAS is confirmed on both screens. Both computers must be signed in to the same account (`account_subject`, a salted hash of the seat `sub`). Paired computers may only send `peer.*` messages today (`service.rs` `commit`). |
| Transports | `crates/tammad/src/ipc/gateway/` | LAN WebSocket (`_tamma-saqr._tcp`, port 47321) and the Cloudflare relay with sealed offline holding (24 h) |
| Remote allowlist | `crates/tamma-saqr/src/allowlist.rs` | Closed method list. Terminal-shaped methods are always refused. |
| Remote attribution | `crates/tammad/src/ipc/saqr.rs` | Remote commands run as principal `device:<id>`, append `REMOTE.COMMAND.ACCEPTED`, and keep a receipt per (device, command id) |
| Cards | `crates/tamma-workflows/src/tasks.rs` | `task.respond` needs `expected_revision` and `command_id`. First answer wins, later ones get a conflict. `resolved_by` stores the principal. |
| Tamma AI seat | `crates/tamma-brain-client` | Device flow sign-in. Every call carries `Authorization: Bearer <seat JWT>` plus an `x-tamma-dpop` proof signed by `device.key`. |
| Device identity | `crates/tamma-brain-client/src/device.rs` | `device.json` (`device_id`, `public_key`, `created_at`) and `device.key` (Ed25519 seed). The id is random: `dev-<uuid>`. Created locally on first use and registered with `/v1/devices/register`. |
| Brain run list | `POST /v1/workflows/active` | Every unfinished root run of the seat, filterable by `device_id` / `thread_id` / `project_id`. Each run carries `run_context.device_id` and the open `wait`. No tokens. |
| Ongoing workflows | `TAMMA_HOME/workflows/workflows.sqlite` (`requirements_runs`, `dev_runs`), `OngoingWorkflows.svelte` | Local store reconciled with `/workflows/active`. The server wins on stage and round. A pending local call wins and is replayed. |

Gaps this design has to close:

- Paired computers can't read, answer or operate. They can only exchange project messages.
- Nothing links a computer's Saqr ids to its `dev-…` id.
- Local actions don't record a computer. Their `principal_id` is a subsystem name such as `tammad.workflows`. Requirements answers record only `person` or `automation`.
- Run tokens are bound to the starting device (`tamma-brain-core/src/token.rs`), so another computer can't answer a Brain wait directly, and a run can't move.
- `devruns_resume` never calls `/workflows/active` (`crates/tamma-workflows/src/devruns/driver.rs`).
- The seat (`brain/session.dat`), `device.key` and the Saqr root key (`saqr.key`) are 0600 files, not keychain items.
- Log redaction (`crates/tamma-core/src/redact.rs`) removes tokens, but not emails or paths.

## 3. Architecture

```text
   Computer A (owner of thread T)                      Computer B
 ┌──────────────────────────────┐                ┌──────────────────────────────┐
 │ tammad                       │                │ tammad                       │
 │  threads / workflows / cards │  Saqr channel  │  mirror of A (read-only)     │
 │  (single writer)             │◄──────────────►│  outbox of commands to A     │
 │  Saqr host + paired peers    │  E2EE, LAN or  │  Saqr host + paired peers    │
 └──────────────┬───────────────┘  relay         └──────────────┬───────────────┘
                │ seat + device proof                           │ seat + device proof
                ▼                                               ▼
        ┌───────────────────────────────────────────────────────────────┐
        │ TammaBrain gateway (brain.tamma.dev)                          │
        │  device directory · pairing codes · Brain run list · transfer │
        └────────────────────────────┬──────────────────────────────────┘
                                     │ signed internal hop
                                     ▼
                          Tamma Elsa cell (Brain runs)
```

There are two channels, and they carry different things:

| Channel | Carries | Never carries |
|---|---|---|
| **Saqr peer channel** (computer ↔ computer, Noise IK end-to-end) | Mirror reads, invalidation events, commands (answers, prompts, stop), hand-off bundles | Tokens, keys or secrets. File contents only when the owner allowed them (§5.3). |
| **TammaBrain gateway** (computer ↔ server, seat + device proof) | Computer list and public pins, pairing-code lookups, Brain run state it already has, run transfer, which computer acted | Thread messages, file contents, paths, emails, tokens, private keys |

The relay sees only what it sees today: routing handles, sizes and timings. It can't open the envelopes.

## 4. Data model

### 4.1 Computer identity

**One id per computer:** the `dev-…` `device_id` from `device.json`.

- It is created locally on first use, with no sign-in needed, so a computer without a seat still has one. This design makes tammad call `DeviceIdentity::load_or_create` at startup instead of only on sign-in.
- It is a random id, not a secret, and not derived from the computer's name.
- Signing in registers it with the seat (`/v1/devices/register`, existing).
- The Saqr host keys stay as the transport identity. During computer pairing, each side sends its `device_id` inside the Noise-protected pairing request. The approving side stores it on the paired device row as a new `brain_device_id` column. With a seat, the approving side also checks it against the gateway directory (§5.2).
- If a key is rotated after a revoke (`device.rs` `rotate`), the computer gets a new id. It is then a new computer and has to pair again. No migration machinery.
- Phones keep their Saqr device id. They have no `device.json`.

**Every action records its computer.** A new nullable `device_id` column goes on `dcb_events` and `command_receipts` (store migration `0005`; old rows stay null).

- Local commands stamp this computer's `device_id`.
- Remote commands stamp the verified paired computer's `brain_device_id`, or the phone's Saqr id. The value comes from the authenticated session, never from a field the sender supplies. Today's `peer.message.deliver` binding works the same way.
- `tasks.resolved_by`, thread approvals and requirements `answered_by` gain a sibling `answered_on_device_id`.
- The UI shows "Answered on Mac Studio" from the local device label, never the OS computer name.

### 4.2 What syncs, and who owns it

| Item | Owner and source of truth | How other computers see it | How they change it | Conflict rule |
|---|---|---|---|---|
| Computer list | The gateway seat directory, or the local paired list without a seat | `/v1/devices/list` (§10.1), refreshed on start and every 5 min | Rename or revoke on any computer | Last writer wins per computer |
| Projects | The computer that has the folder | Mirror: `project_id`, name and repo identity (a salted hash of the normalized git remote). **No path.** | Not editable remotely in v1 | Owner wins |
| Threads | The owner computer | Mirror: title, kind, work state, owner, last activity. With "Read" scope, also messages and documents on demand (§5.3). | Commands to the owner: prompt, steer, stop, rename | Owner applies commands in arrival order (last writer wins). The mirror is replaced wholesale. |
| Local workflow runs | The owner computer | Mirror of `workflow.list` / `workflow.read` | `workflow.cancel` command (Operate scope) | Owner wins |
| Brain runs | **The Brain cell** (existing rule: the server wins) | `/v1/workflows/active` is seat-wide, so it works even when the owner is offline. It gains `owner_device_id`. | The answer goes to the owner, which calls `respond` (§6) | Server wins |
| Cards (`tasks`) and thread approvals | The owner computer | Mirror of `inbox.list`, plus Brain waits from `/workflows/active` | `task.respond` with `expected_revision` | **First answer wins.** A late answer gets "Already answered on X". |
| Ongoing list | Built locally from the local runs, the mirrors and `/workflows/active` | – | – | Server wins for Brain runs, owner wins for the rest |
| Settings, provider accounts, autonomy dial | Each computer | Not synced in v1 | – | – |

### 4.3 Mirror store

- A new `TAMMA_HOME/sync/mirror.sqlite`, owned by tammad:
  - `mirror_computers(device_id, label, platform, last_sync_at_ms, scope)`;
  - `mirror_items(device_id, kind, item_id, revision, data_json, fetched_at_ms)`, where `kind` is `project|thread|run|card`.
- Each item is replaced whole when the owner sends a newer revision. No field merging.
- Unpairing or revoking a computer deletes its rows.
- Sync reuses the phone pattern:
  - `events.resume` with `subscribe:true` sends invalidations (`seq`, `type`);
  - tammad then re-reads only the changed lists;
  - a gap over 128 events, or an unknown store, means a full re-read.
- The UI reads mirrors through the same projection store it already uses. Each item carries its owner, so views can label it ("on Windows PC") and route commands.
- When the owner is offline, the mirror shows the last copy, marked "Last seen 14:02". It never claims to be live.

## 5. Pairing and auth

### 5.1 Today

Computer B pastes computer A's `tamma://pair` link into **Add another computer**. Both screens show a 4-character SAS. The person confirms it on B and approves it on A. Both must be signed in to the same account. This keeps working.

### 5.2 Pairing code (with a seat)

The link is long and easy to paste in the wrong place. With a seat, pairing uses a short code instead:

1. On A: **Settings → Devices → Add a computer → Show a code.**
   - A creates a normal Saqr invitation.
   - A shows a 10-character Crockford code (50 bits), grouped `XXXXX-XXXXX`, valid for 5 minutes.
   - A derives two values from the code: `lookup = HKDF(code, "tamma-pair/lookup")` and `invitation_key = HKDF(code, "tamma-pair/invite")`.
   - A sends the gateway only `lookup`, plus its **public** pairing bundle: host id, signing and Noise fingerprints, relay handle, and LAN route hints with no addresses outside private ranges.
   - The invitation itself is sealed under `invitation_key`.
2. On B: **Add a computer → Enter a code.**
   - B derives the same two values.
   - B redeems `lookup` with the gateway. The gateway answers only to a device on the **same seat**, so this also enforces "same account".
   - B opens the sealed invitation with `invitation_key` and runs the existing Saqr pairing.
3. Both screens show the 4-character SAS. The person approves on A. B confirms it saw the same code.
4. A picks the **scope** for B (§5.3). Pairing finishes.

Rules for the code:

- It is shown only on A's screen and typed only into B's Tamma dialog.
- It is never logged, never put in a URL, never sent to the gateway in clear, and never pasted into a chat or an agent prompt.
- The dialog field is a password-style input that isn't saved in drafts.
- It is single use. The gateway deletes the lookup on redeem or expiry and allows 5 redeem attempts per seat per 5 minutes.
- The gateway can't pair on its own: it never learns `invitation_key`, and the SAS step catches a swapped bundle.

**Without a seat (cheap option, Phase 6, optional).** On a LAN, B finds A through mDNS instead of the gateway. The code carries the invitation key and a fingerprint prefix. This needs no server, but it drops the "same account" check: approval on A plus the SAS becomes the only guard. See product question 1.

### 5.3 Scopes per paired computer

The owner computer decides what each paired computer may do **to it**. This is stored on the Saqr device row and enforced in `Saqr::commit`, replacing today's "desktops may only send `peer.*`" rule.

| Scope | Allows (remote methods) | Default |
|---|---|---|
| **Status** | `device.list`, `remote.ping`, `project.list` (new, no paths), `thread.list`, `workflow.list`, `inbox.list`, `events.resume`, `command.status`, `peer.*` | On |
| **Answer** | Status, plus `task.respond`, `thread.respond` (approvals) | On |
| **Read** | Status, plus `thread.read`, `thread.messages`, `workflow.read`, documents. These can include text the agents quoted from files. | Off |
| **Code** | Read, plus `diff.read` (file contents) | Off |
| **Operate** | Answer, plus `orc.prompt`, `orc.steer`, `orc.stop`, `thread.send`, `thread.interrupt`, `workflow.start`, `workflow.cancel`, `handoff.receive` | Off |

- Turning Read, Code or Operate on is the owner's explicit choice to let that content or control leave the computer. Each toggle says plainly what it sends.
- Existing paired computers keep `peer.*` only until the owner widens them.
- Scopes are one-way. A may allow B to operate it while B allows A only Status.

### 5.4 Auth on every call, and revocation

- Each command uses the existing Saqr session: Noise IK, a DPoP proof per command, and a generation fence. Commands carry a UUIDv7 `command_id` and are receipted. Nothing new.
- **Revoke one computer:** existing `device.revoke` on the owner. This deletes envelope keys, closes sessions and bumps the generation.
- **Revoke from anywhere (with a seat):** `POST /v1/devices/revoke` from any computer of the seat. Other computers see `status: revoked` in the directory on their next refresh and run a local `device.revoke` for it. Simple polling, no push needed.
- **Sign out of the seat:** paired computers stay paired, but `peer.*` and everything beyond Status are refused (`SIGN_IN_REQUIRED`) until the computer signs in to the same account again. This is today's rule, extended.

## 6. Remote approval: which computer a run's actions belong to

**A run belongs to exactly one computer, its owner: the computer that executes it.**

- Every tool call, file write, git push and provider turn happens on the owner.
- They are governed by the owner's autonomy dial, Action Catalog and always-escalate floor.
- An answer from another computer is an input to the owner's run. It is never a way to run something elsewhere.
- Events record both: `device_id` (where it ran) and `answered_on_device_id` (where the person clicked).

### 6.1 Local runs and cards

1. B shows A's card from the mirror and sends `task.respond {task_id, expected_revision, response, ...}` with a new `command_id`.
2. A applies it as principal `device:<B>`, stamps `device_id = B` on the events, and replies with a receipt.
3. If the revision moved, B gets a conflict and shows "Already answered on <computer>".

### 6.2 Brain runs

The run token is bound to A's device key, and tokens never leave a device. So B never calls `respond` itself:

1. B shows the wait from `/v1/workflows/active`. This works even when A is offline, because the question comes from the server.
2. B sends `brain.respond {run_id, wait_id, choice, answer?}` to A over the peer channel. This is a new remote method in the Answer scope.
3. A calls `POST /v1/workflows/respond` with its own token and the new `on_device_id: B` field (§10.1). A then updates its ongoing store as if the person had answered locally.
4. Answer text for requirements, triage and debug waits stays on the computers, which is today's rule: the gateway forwards only `choice`.

### 6.3 Owner offline

- `task.respond` and `brain.respond` become **holdable** for paired computers: sealed, held by the relay for up to 24 hours, applied when A reconnects. Phones keep them live-only until the phone UI shows the pending state.
- B shows **"Sends when Mac Studio is back"**, the same pattern as the phones' "Unsent — sends on reconnect".
- When A applies a held answer, the normal revision and wait checks run. A stale answer fails safely with a conflict, and B is told.

### 6.4 Answers that must be given at the owner

Some approvals should need the person at the owner computer, whatever the scope. Proposed: the actions in the always-escalate floor, such as reading a secret, installing a runner, or a destructive action outside the worktree. B shows these cards read-only, with "Approve this on Mac Studio". See product question 3.

## 7. Hand-off

A hand-off moves a thread, and its open runs, so that it continues on another computer. It is not a live session move. Provider sessions stay on the computer that ran them, and the new computer starts fresh with a textual summary, like T3's portable handoffs.

### 7.1 Preconditions

- The thread is idle: no turn running. The dialog offers **Stop and hand off** or **Hand off when this turn ends**.
- The target has Operate scope on the source's side, and the source has the target paired with at least Status.
- The target has the project. It matches by repo identity hash, or offers to clone from the same remote.

### 7.2 Steps

1. **Source A: offer.** `handoff.offer {thread_id, to_device_id}`.
   - A checks the thread is idle and marks it `handing_off`. New prompts on A are refused with "Moving to <computer>".
2. **A: code.** With the person's consent in the dialog, A commits uncommitted work to `tamma/handoff/<short-id>` and pushes it to the project's own git remote. Code never travels through Tamma.
3. **A: Brain runs.** For each open Brain run of the thread, A calls `POST /v1/workflows/transfer {run_token, to_device_id}` and gets a `transfer_id`. The run stays A's until it is claimed.
4. **A → B: bundle.** A sends `handoff.receive` over the peer channel, sealed end to end. The bundle holds:
   - the thread record, messages and documents;
   - open cards;
   - the local run state, without `bookmark_token`;
   - the branch name and commit SHA;
   - the Brain `run_id` and `transfer_id` pairs;
   - the salted wire ids of those runs, so B can match them.

   It holds **no tokens, keys or file contents**.
5. **B: claim and import.**
   - B fetches the branch and checks it out in a new worktree.
   - B calls `POST /v1/workflows/claim {run_id, transfer_id}` for each run and gets its own `run_token`.
   - B creates the thread with the **same `thread_id`**, owned by B.
   - B starts a fresh provider session with a budgeted summary of the history.
   - B then acks.
6. **A: finish.** On the ack, A marks the thread **Moved to <computer>**: read-only, history kept, with a link to the mirror on B. A keeps its worktree until the person removes it.

### 7.3 Failure

- Before B's ack, A still owns the thread. If anything fails or times out (10 minutes), A clears `handing_off` and calls `/v1/workflows/transfer/cancel`.
- An unclaimed transfer expires on the server after 15 minutes. The pushed branch is harmless.
- After the ack, B owns it. Handing back is just another hand-off.

There is no two-owner state: ownership changes only on the ack. A run claimed but not acked stays B's. A shows it in its mirror and the person continues on B.

### 7.4 No git remote

If the project has no remote, the dialog offers **Send the changes directly to <computer>**. The change is sent as a git bundle over the peer channel. It is the only path where file contents travel through Tamma, and it needs this explicit, per-hand-off choice. See product question 4.

## 8. Remote daemon control

With **Operate** scope, B can drive A as if it were sitting there, within the remote allowlist:

- start a run or chat in one of A's projects;
- prompt, steer or stop the orchestrator and threads;
- answer cards;
- cancel workflows;
- receive hand-offs.

All of it executes on A as principal `device:<B>`, under A's governance.

**Never remote, whatever the scope:**

- terminals, shells or PTYs (today's `REMOTE.PTY_FORBIDDEN`);
- file reads beyond `diff.read` pages;
- configuration changes;
- provider sign-in;
- secrets;
- pairing, approving or revoking devices;
- backups.

**UI:**

- The sidebar groups threads by computer: **This Mac**, **Windows PC**.
- The composer gets a **Run on** picker that lists only computers that allow Operate.
- Each remote thread header shows the owner, plus "Offline since …" when unreachable.
- Phones use the same allowlist later, so mobile gets the same powers through one gate.

## 9. Security model

### 9.1 Rules

1. **No tokens, keys or file contents leave a computer unless the owner turns that on.**
   - Seat tokens, run tokens, `device.key` and Saqr private keys never leave.
   - File contents leave only through the Code scope, or a per-hand-off direct send.
   - Public keys and fingerprints are not secrets.
2. **The pairing code is never pasted into chat and never logged.** It is shown on one screen and typed into one dialog. The gateway stores only an HKDF-derived lookup.
3. **Every action records which computer did it** (§4.1). The value comes from the authenticated session.
4. **Simple conflicts:** single owner per item; first answer wins for cards; the server wins for Brain runs; last writer wins for labels.
5. **No emails or paths in events or logs.**
   - Sync events carry ids, kinds, states, timestamps and labels only.
   - Project mirrors carry no path.
   - Phase 1 extends `redact.rs` to replace email addresses and home-folder paths in every log line. Events get a debug-build check that fails on an absolute path or an email.
6. **Secrets only in the OS keychain.**
   - New secrets, such as in-flight pairing state, go to the keychain from day one. Scopes and mirrors are not secrets.
   - Phase 1 also moves today's file-based secrets there: `brain/session.dat`, `device.key` and the Saqr root key `saqr.key`.
   - Each is wrapped by a keychain item scoped by a hash of the state root, the same pattern as `provider_keychain.rs`. Files are migrated once and then deleted.

### 9.2 What each party can see

| Party | Can see | Can't |
|---|---|---|
| TammaBrain gateway | Seat's computer ids, labels, platforms, public pins, last-seen times; pairing lookups; Brain run state it already holds; which computer answered or claimed | Thread content, file contents, paths, tokens it didn't issue, private keys, `invitation_key` |
| Relay | Routing handles, sizes, timings (as today) | Envelope contents |
| A paired computer | What the owner's scope allows | Anything outside the allowlist; terminals; secrets |
| Someone with the pairing code but not on the seat | Nothing: the gateway refuses the lookup | – |

### 9.3 Threats

| Threat | Defence |
|---|---|
| Gateway compromised or malicious | It sees metadata only. It can't read the peer channel (Noise IK). It can't complete a pairing without `invitation_key`. A swapped bundle fails the SAS check on both screens. Worst case: denial of service. |
| Stolen laptop | Revoke it from any other computer (§5.4). Other computers drop it on their next directory refresh, and the gateway refuses its proofs. |
| A paired computer turns hostile | It is bounded by its scope and the allowlist. It can't pass the owner's always-escalate floor or local-only approvals (§6.4), and it can't open a terminal. |
| Replay of a command or proof | UUIDv7 command ids with receipts, DPoP `jti`, and generation fences (existing). The gateway refuses a repeated device proof (existing). |
| Pairing code shoulder-surfed | 5-minute, single-use, same-seat-only lookup, and SAS on both screens. |
| Old run token used after a hand-off | The cell bumps `owner_epoch` on claim and refuses tokens with an older epoch (§10.2). |
| Brain run answered twice from two computers | The owner applies answers in order. The cell refuses a second answer to the same `wait_id` with `409`, and the second computer shows "Already answered". |

## 10. API shapes

All new gateway routes are `POST` with JSON. They carry the usual `Authorization: Bearer <seat JWT>`, an `x-tamma-dpop` proof from the calling device, and `x-tamma-protocol-version: v2`. Ids are 1–256 characters, times are Unix ms, and unknown fields are refused. Errors use the existing `{code, message}` body.

### 10.1 TammaBrain gateway

**Device directory**

```jsonc
// POST /v1/devices/list            (any device of the seat)
// → 200
{ "devices": [ {
    "device_id": "dev-…",
    "label": "Mac Studio",                     // user-chosen; default "Tamma Desktop"
    "platform": "macos" | "windows" | "linux" | "ios" | "android",
    "key_thumbprint": "…",
    "status": "active" | "revoked",
    "registered_at_ms": 0,
    "last_seen_at_ms": 0,                      // last authenticated call, rounded to 1 min
    "sync": {                                  // absent until the device publishes it
      "host_id": "…",                          // Saqr logical host id
      "signing_fingerprint": "…",              // b64url SHA-256 of the Saqr signing key
      "noise_fingerprint": "…",
      "relay_handle": "…",                     // Saqr signing JWK thumbprint
      "updated_at_ms": 0
    }
} ] }

// POST /v1/devices/update          (the device itself)
{ "label": "Mac Studio", "platform": "macos",
  "sync": { "host_id": "…", "signing_fingerprint": "…", "noise_fingerprint": "…", "relay_handle": "…" } }
// → 200 { "device_id": "dev-…", "updated_at_ms": 0 }
// The label is 1–64 characters, emails refused. The label is last writer wins; a rename from another computer uses
// { "device_id": "dev-…", "label": "…" } and needs the caller to be an active device of the seat.
```

**Pairing codes**

```jsonc
// POST /v1/pairing/codes           (computer A)
{ "lookup": "<b64url 32 bytes>",                // HKDF(code, "tamma-pair/lookup"); never the code
  "bundle": {
    "host_id": "…", "device_id": "dev-…",
    "signing_fingerprint": "…", "noise_fingerprint": "…", "relay_handle": "…",
    "route_hints": ["ws://192.168.1.3:47321/saqr"],   // private-range LAN only; may be empty
    "sealed_invitation": "<b64url>"             // XChaCha20-Poly1305 under HKDF(code, "tamma-pair/invite")
  },
  "expires_in_ms": 300000 }                     // ≤ 300000
// → 201 { "pairing_id": "…", "expires_at_ms": 0 }

// POST /v1/pairing/redeem          (computer B, same seat only)
{ "lookup": "<b64url 32 bytes>" }
// → 200 { "pairing_id": "…", "bundle": { …as above… }, "expires_at_ms": 0 }
// → 404 code "pairing_not_found"    (unknown, expired, used, or another seat's; one answer for all four)
// → 429 code "pairing_rate_limited" (more than 5 redeems per seat per 5 min)
// Single use: the row is deleted on the first successful redeem.

// POST /v1/pairing/cancel          (computer A)
{ "pairing_id": "…" }  // → 200 { "cancelled": true }
```

The gateway stores `lookup` and `bundle` only until redeem or expiry, and never logs either.

**Brain runs across computers**

```jsonc
// POST /v1/workflows/active        (existing; additions only)
// each run gains:
{ "owner_device_id": "dev-…",       // the device the current token is bound to
  "owner_epoch": 1,
  "transfer": { "transfer_id": "…", "to_device_id": "dev-…", "expires_at_ms": 0 } }  // only while pending

// POST /v1/workflows/respond       (existing; additions only)
{ …, "on_device_id": "dev-…" }      // optional: where the person answered. Must be an active device
                                    // of the seat, else 400 "bad_on_device". Defaults to the caller.
// POST /v1/workflows/cancel        (existing; same optional "on_device_id")

// POST /v1/workflows/events        (existing; each event gains)
{ "device_id": "dev-…",             // the device whose proof made the call
  "on_device_id": "dev-…" }         // when it differs

// POST /v1/workflows/transfer      (current owner)
{ "run_token": "…", "to_device_id": "dev-…", "client_request_id": "…" }
// → 200 { "protocol_version": "v2", "run_id": "…", "transfer_id": "…", "expires_at_ms": 0 }
// Root runs only; children follow their root. 409 "transfer_pending" if one is open.
// The owner keeps full use of the run until it is claimed.

// POST /v1/workflows/claim         (target device; its proof is the binding)
{ "run_id": "…", "transfer_id": "…", "client_request_id": "…" }
// → 200 { "protocol_version": "v2", "run_id": "…", "run_token": "…", "owner_device_id": "dev-…",
//         "owner_epoch": 2, "state": { …same shape as an /active run… } }
// 404 "transfer_not_found" (unknown, expired, cancelled, or to another device).
// Repeating with the same client_request_id replays the answer.

// POST /v1/workflows/transfer/cancel   (current owner)
{ "run_token": "…", "transfer_id": "…" }  // → 200 { "cancelled": true }
```

**Erase and revoke:** `/v1/devices/revoke` (existing) also deletes the device's open pairing codes and pending transfers to it. `/v1/seats/erase` (existing) also deletes the directory rows.

### 10.2 Tamma Elsa cell (`/internal/brain/v1/*`)

The gateway owns tokens. The cell owns who the run belongs to.

```jsonc
// Instance state gains: owner_device_id (initially run_context.device_id), owner_epoch (initially 1).

// POST /internal/brain/v1/workflows/reassign
{ "caller": { "pool": "desktop", "tenant_id": "…" },
  "run_id": "…", "transfer_id": "…",
  "from_device_id": "dev-…", "from_epoch": 1,
  "to_device_id": "dev-…", "by_device_id": "dev-…" }
// → 200 { "owner_device_id": "dev-…", "owner_epoch": 2 }
// 409 "owner_changed" if from_device_id/from_epoch no longer match. Idempotent on transfer_id.
// Child instances follow their root.

// Every existing signed call (next-step, respond, cancel, events) gains in its caller block:
{ "caller": { …, "device_id": "dev-…", "owner_epoch": 1, "on_device_id": "dev-…"? } }
// The cell refuses an owner_epoch below the instance's with 409 "owner_changed".
// The gateway maps that to 409 for the client, which then reads /workflows/active.

// Events gain device_id and on_device_id. Active-run rows gain owner_device_id and owner_epoch.
// respond on a wait_id already answered → 409 "wait_answered" (a 409 today; this gives it a code).
```

### 10.3 Desktop (tammad IPC and Saqr remote methods)

**New local IPC** (Desktop UI → tammad):

| Method | Params → result |
|---|---|
| `sync.computers.list` | `{}` → `{computers:[{device_id, label, platform, paired, scope, online, last_sync_at_ms, status}]}` |
| `sync.pair.code.create` | `{}` → `{pairing_id, code, expires_at_ms}`. The code is returned to the UI only and never logged. |
| `sync.pair.code.redeem` | `{code}` → `{pairing_id, sas, remote_label}`, then the existing `device.peer.complete` |
| `sync.scope.set` | `{device_id, scope:{status, answer, read, code, operate}}` → `{scope}` |
| `sync.mirror.list` | `{kind?, device_id?}` → `{items:[{device_id, kind, item_id, revision, data, fetched_at_ms}]}` |
| `sync.send` | `{device_id, method, params, command_id}` → `{receipt}` or `{queued:true}`. Routes a command to the owner. |
| `handoff.offer` / `handoff.status` / `handoff.cancel` | `{thread_id, to_device_id, push_branch: bool, send_bundle: bool}` → `{handoff_id, state}` |

**New Saqr remote methods** (computer → computer, gated by scope):

| Method | Delivery | Scope |
|---|---|---|
| `project.list` | live | Status |
| `brain.respond {run_id, wait_id, choice, answer?}` | holdable | Answer |
| `thread.messages`, `document.read` (new) | live | Read |
| `workflow.start`, `workflow.cancel`, `thread.send`, `thread.interrupt` | live | Operate |
| `handoff.receive {bundle}` → `{ack}` | live | Operate |
| `task.respond`, `thread.respond` | becomes holdable for paired computers | Answer |

## 11. Phases

Each phase ships as one PR per step, each with tests. Each phase is usable on its own.

| Phase | What the person gets | Desktop | TammaBrain gateway | Tamma cells |
|---|---|---|---|---|
| **1. See and answer** | Paired computers show each other's threads, runs and cards, and can answer cards. Uses today's link pairing. | Yes | – | – |
| **2. Computers and codes** | A computer list from the seat, pairing by code, revoke from anywhere, other computers' Brain runs visible even when they are offline | Yes | Yes | – |
| **3. Brain answers across computers** | Answer a Brain run's question on any computer, including while the owner sleeps | Yes | Yes | Yes |
| **4. Hand-off** | Move a thread and its runs to another computer | Yes | Yes | Yes |
| **5. Remote control** | Run work on another computer from this one | Yes | – | – |
| **6. Optional** | LAN pairing without a seat; phones join the seat directory | Yes (+ iOS/Android) | Maybe | – |

### Phase 1 steps (Desktop only)

1. **Secrets to the keychain, and logs without emails or paths.**
   - Move `session.dat`, `device.key` and `saqr.key` into keychain-wrapped storage.
   - Extend `redact.rs` to emails and home-folder paths.
   - Add an event-payload check in debug builds.
   - Tests: migration round-trip, a missing keychain falls back to a clear error, redaction cases.
2. **One computer id and actor stamping.**
   - `load_or_create` at startup.
   - Store migration `0005` (`device_id` on `dcb_events` and `command_receipts`).
   - Stamp local and remote commands.
   - Add `brain_device_id` on Saqr device rows, sent in the pairing request.
   - Add `answered_on_device_id` on tasks, approvals and requirements.
   - Tests: every command path stamps; a remote field can't spoof the stamp.
3. **Scopes.**
   - Per-device scope column.
   - Scope check in `Saqr::commit` replaces the `peer.*`-only rule.
   - A scope picker in the approval dialog and on each paired computer.
   - Existing computers keep `peer.*` only.
   - Tests: each method against each scope; PTY is always refused.
4. **Mirror.**
   - `mirror.sqlite`.
   - Outbound subscription per paired computer (`events.resume subscribe:true`).
   - Re-read on invalidation, with `project.list` (no paths).
   - Sidebar section per computer and "Last seen" labels.
   - Also call `/workflows/active` in `devruns_resume`.
   - Tests: invalidation-driven refresh, a gap leads to a full re-read, unpair deletes rows, offline labels.
5. **Answer from another computer.**
   - `sync.send` for `task.respond` / `thread.respond` (live).
   - "Already answered on X" on conflict.
   - "Answered on <computer>" in both timelines.
   - Tests: first answer wins across two daemons over a fake LAN; receipt replay; attribution on both sides.

## 12. What we took from T3 Code, and what we did differently

- **Taken:**
  - Identity is separate from the route, and saved routes are hints that must prove themselves (`remote.md`).
  - Pairing grants are short-lived and single-use, with a scope that can only narrow (`environment-auth.md`).
  - DPoP-bound credentials; revoking a key revokes its sessions.
  - The cloud relay is a broker, not a store (`t3-connect.md`).
  - Handoffs are textual, budgeted summaries, never a provider-native session move (`context-handoffs.md`).
- **Different:**
  - T3 environments are servers that clients connect to. Each Tamma computer is both a host and a client of its peers, because the same person owns all of them and each runs its own work.
  - T3 stores pairing codes in plaintext. We store only an HKDF lookup on the gateway, and the code never reaches any server.
  - T3 records the session, not the device, per action. We stamp a computer id on every event.
  - We have no SSH or Tailscale launcher. Tamma already has LAN plus relay. Tailscale can be added later as another route hint without changing this design.

## 13. Product questions

1. **Sync without a seat.** Should two computers on the same network be able to pair with no Tamma AI sign-in (Phase 6)? It's cheap, but it drops the "same account" check, so the SAS and the approval are the only guard.
2. **Default scope for a newly paired computer.** Proposed: Status + Answer on; Read, Code and Operate off. Or should Read be on by default between your own computers?
3. **Approvals that must happen at the owner computer.** Proposed: actions in the always-escalate floor (secrets, runner installs, destructive actions outside the worktree) can only be approved on the computer that runs them. Agree, or should any paired computer with Answer scope approve everything?
4. **Hand-off without a git remote.** Offer "Send the changes directly" (a git bundle through the encrypted channel, chosen per hand-off), or require a remote and say so?
5. **Offline answers.** Is up to 24 hours of holding right for answers queued for a sleeping computer? Should they expire sooner for time-sensitive approvals?
6. **Settings.** Keep settings (autonomy dial, providers, roles) per computer in v1, or sync some of them, such as roles and the autonomy dial?
7. **Device limit.** Lite allows 2 devices per seat. Should Full Brain seats have a computer limit for sync, and what number?
