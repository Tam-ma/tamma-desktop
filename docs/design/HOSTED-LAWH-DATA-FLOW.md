# Hosted Lawh: data flow

This page records what hosted Lawh ("Decisions on the web") sends to Tamma's Cloudflare
deployment, where it is kept, for how long, who can read it and how it is exported and erased.
It describes the code as built; it is not a legal text.

Code:

- Desktop switch and data controls: [`WebDecisionsPanel.svelte`](../../apps/desktop/src/lib/components/prefs/WebDecisionsPanel.svelte), [`hosted.svelte.ts`](../../apps/desktop/src/lib/lawh/hosted.svelte.ts)
- Daemon gate, sync loop, export and erase: [`lawh_hosted.rs`](../../crates/tammad/src/ipc/lawh_hosted.rs), [`lawh.rs`](../../crates/tammad/src/ipc/lawh.rs)
- Outgoing mirror and minimisation: [`hosted.rs`](../../crates/tamma-lawh/src/hosted.rs), [`minimize.rs`](../../crates/tamma-lawh/src/minimize.rs)
- Server: [`app-worker.ts`](../../packages/lawh-server/src/app-worker.ts), [`tenant-do.ts`](../../packages/lawh-server/src/tenant-do.ts), [`sealed.ts`](../../packages/lawh-server/src/sealed.ts), [`wrangler.toml`](../../packages/lawh-server/wrangler.toml)
- Tests: [`gdpr.test.ts`](../../packages/lawh-server/test/gdpr.test.ts), [`hosted_sync.rs`](../../crates/tamma-lawh/tests/hosted_sync.rs), [`lawh_hosted_tests.rs`](../../crates/tammad/src/ipc/lawh_hosted_tests.rs), [`lawh_sign_in.rs`](../../crates/tammad/tests/lawh_sign_in.rs), [`hosted-access.test.ts`](../../apps/desktop/src/lib/lawh/hosted-access.test.ts)

## 1. When anything is sent

| State | Decisions tab | Uploads | Background sync |
|---|---|---|---|
| Signed out | hidden; decisions answered in the chat | none (`LAWH.SIGNED_OUT`) | not started |
| Signed in, switch off (default) | hidden; decisions answered in the chat | none (`LAWH.NOT_ENABLED`) | not started, no timer, no backfill |
| Signed in, switch on | shown | pages the person publishes, answers, comments | every 60 s while on |

- The switch is per Tamma account, stored locally in `hosted_consent` (key: a hash of the
  account subject). It starts off. Settings shows what is sent before the switch.
- Turning it off stops uploads at once; the sync loop goes dormant on the next tick and no
  queued item is sent.
- Every change is recorded as `WORKSPACE.HOSTED.CONSENT_CHANGED` in the local event log.

## 2. What is sent

Only what a decision page needs:

| Item | Sent |
|---|---|
| Page files (HTML, CSS, images) the agent published | yes, after minimisation |
| Decision wording and options | yes, after minimisation |
| Answers and answer notes | yes, after minimisation |
| Comments | yes, after minimisation |
| Account id (subject from the Tamma seat) | yes, as the author of answers and comments |
| Chat transcripts, context store, repository contents, environment | no |

Minimisation, on this computer, before upload (`Minimizer`):

1. The secret scanner reads the raw value first; a hit blocks the item (it stays local, state
   "blocked").
2. Home folders become `~`; environment variable values (12+ characters) become `[env]`.
3. Context-store content is removed: `.seg`, `.zst` and `index.sqlite` files and files under the
   context folder are never uploaded; `<!-- tamma:context -->` blocks and paths into the context
   folder are replaced with `[context-store content removed]`.
4. Logs and test output (`.log`, `.txt`, `<pre>` blocks) are cut to the first and last 40 lines,
   at most 4096 bytes each end.
5. The scanner reads the minimised value again.

## 3. Where it is kept

| Store | Location | Encryption |
|---|---|---|
| Workers (app and content origins) | Cloudflare; HTTPS only, plain `http://` requests get 404 | TLS in transit |
| Durable Object per workspace (SQLite) | EU jurisdiction: every stub is taken through `namespace.jurisdiction("eu")` | Cloudflare at-rest encryption, plus sealing (below) |
| R2 bucket for page files | EU jurisdiction (`jurisdiction = "eu"` in `wrangler.toml`; CI creates it with `--jurisdiction eu`) | Cloudflare at-rest encryption |

Sub-processor: Cloudflare (Workers, Durable Objects, R2).

### Sealing and crypto-shredding

Answer notes, comment bodies, the person-identifying part of each activity-feed entry and every
idempotency receipt are stored sealed with AES-256-GCM:

- each account has its own data key, wrapped by the workspace key;
- the workspace key is wrapped by a key derived (HKDF-SHA-256) from the deployment seed and the
  workspace id;
- each value is bound to its workspace, key scope and purpose (additional data), so it opens
  nowhere else.

Receipts are sealed before the write that stores them, so their response is never stored in
plaintext; only ids and counters sit beside it. A key is created only for a current member.

Erasing an account deletes its key; erasing a workspace deletes every key. Rows are also
hard-deleted, so a copy of an old row cannot be opened either.

## 4. Who can read it

- Every API and web route needs a Tamma seat (DPoP-bound) and membership of the workspace.
  Unauthenticated and cross-workspace requests get 401/404; page files are served only on
  short-lived signed URLs.
- Roles: viewer can read and export; member can answer and comment; admin can erase the
  workspace. Any member can erase their own account's data.

## 5. Retention

- 12 months (365 days) after the last activity on a page (publish, answer or comment), the page
  and everything attached to it (versions, files and their R2 blobs, decisions, answers,
  comments, feed entries) is hard-deleted.
- Idempotency receipts, sign-in handoffs and replay records older than their window are deleted
  in the same pass.
- The workspace Durable Object sets an `alarm()` for the earliest expiry and purges when it fires.
  A failed R2 delete is queued and retried by the alarm every hour.
- Each purge writes an audit row (counts only).

## 6. Export and erasure

| Action | Desktop | Server |
|---|---|---|
| Export | Settings → "Export my data": `lawh.hosted_export`, saved as `tamma-lawh-export-<time>.json` (mode 0600) in Downloads | `GET /api/t/:tenant/export` (viewer+) |
| Erase workspace | Settings → delete, with an inline confirmation: `lawh.hosted_delete_workspace` | `DELETE /api/t/:tenant` (admin) |
| Erase my account's data | Settings → delete, with an inline confirmation: `lawh.hosted_delete_account` | `DELETE /api/t/:tenant/account` (member) |
| Erasure hook (support, account closure) | — | `POST /internal/erase` with the `LAWH_ERASURE_TOKEN` bearer |

- The export (`tamma-lawh-export/v1`) holds members, pages with every version and file
  (base64), decisions, answers, comments, the activity feed, receipts and the audit log.
- Erasing a workspace hard-deletes every table (pages, versions, files, decisions, answers,
  comments, feed, receipts, handoffs, members, data keys), sweeps the workspace's R2 prefix and
  revokes every signed URL and live connection.
- Erasing an account removes its answers, comments, feed entries, receipts, membership and its
  data key. If it was the last member, the whole workspace is erased.
- Export, erasure and the lookup Desktop makes before them (`GET /api/me?provision=0`) never
  create a hosted workspace or add a member: an unknown or erased workspace answers 404 and no
  row is written. With nothing on the server, Desktop's erase clears only this computer's copy.
- Erasing turns the switch off first and waits for any sync pass in flight to stop, so nothing
  is sent (and no workspace re-created) after the server's erasure. A pass also re-checks the
  switch before linking, before each upload and before each pull.
- After an erase, Desktop clears the local outbox and hosted mirror for that workspace and turns
  the switch off.

## 7. Audit

- Server: an `audit` table per workspace records `export`, `erase_workspace`, `erase_account`
  and `retention_purge` with the time, who asked (`member` or `system`) and counts. It holds no
  content and survives the erase it records.
- Desktop: `WORKSPACE.HOSTED.CONSENT_CHANGED`, `WORKSPACE.HOSTED.EXPORTED` and
  `WORKSPACE.HOSTED.ERASED` in the local event log, with counts only.
