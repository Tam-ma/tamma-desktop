# @tamma/mobile — Expo companion (D7-4 / D7-5)

The phone is a remote for the workstation's resident `orc`. It never runs a
terminal. Every surface renders the E2EE-synced cache, and every action is a
DPoP-signed, idempotent UUIDv7 command that the workstation daemon executes
and acknowledges.

| Surface | What it shows | What it can do |
| --- | --- | --- |
| Inbox | Lawh and Task View decision cards, with always-escalate cards first | approve / reject / vote, using CAS revisions and an explicit floor acknowledgement |
| orc | one resident thread per project, sub-thread intervention cards, the Autonomy Dial (70–100) | prompt or steer `orc`, intervene, and make audited policy edits |
| Workflows | stages, the provider chain, PR/CI status, a summary-first turn diff reader | bookmark, page hunks in pages of 256 KiB or less, and stop |
| Quotas & cost | provider account chips, 5h / weekly / monthly quota bars, failover notices, the `PROVIDER.QUOTA.RECOVERED` badge, the budget ring | inspect a context handoff |
| Settings | the route indicator (LAN, Tailscale, E2EE Relay or Offline), QR + 4-character SAS pairing, devices, notification and voice settings, the queue, the relay privacy statement | revoke a device (you must type its name), and retry, edit or remove queued items |

## Layout

- `src/core`, `src/commands`, `src/transport`, `src/pairing`: the store, DPoP, UUIDv7, the sealed frame channel and the route manager (LAN/mDNS, then Tailscale, then the Cloudflare relay).
- `src/queue`: the D7-5 offline queue, with six states: `queued-local`, `sending`, `delivered`, and then `acked`, `failed` or `superseded`. Relay holds appear as `sending` with a hold note. A relay hold that expires before delivery becomes `failed: expired — not delivered`.
- `src/sync`, `src/push`: cache-first sync, and the content-free wake handler. A push carries `{ wakeCode }` and nothing else. On a wake the app syncs, then builds notifications from the local cache. This folder also has the Live Activity projector.
- `src/surfaces`: pure view-models and controllers, one file per surface. These are what the tests cover.
- `src/components`, `src/screens`, `App.tsx`: the React Native rendering layer. `Touchable` is the only pressable component, and it enforces the 44 pt minimum touch target.
- `src/platform/expo.ts`: native adapters (SecureStore, SQLite, notifications, ActivityKit, speech). If a native module is missing, the adapter reports it as unavailable and does not fake a result.

The relay envelope, hold states, wake payload and privacy statement are imported from `apps/relay/src`
(`@tamma/relay/*`). They are not copies, so the phone and the relay cannot drift apart.

## Scripts

```sh
pnpm --filter @tamma/mobile typecheck
pnpm --filter @tamma/mobile test      # hermetic Vitest; no Xcode or Android SDK needed
pnpm --filter @tamma/mobile start     # Expo dev server (demo host wired in)
```
