# Benchmark test seat

A benchmark kit signs in with its own **test seat**, never with a borrowed
copy of someone's seat. Test seats can be created and managed directly from
GitHub Actions in `Tam-ma/tamma-desktop-web` using the **Make test seat** and
**Manage test seat** workflows (no browser click required), or from the
identity portal's `/admin` page. Pick `paid` for setup 2 or `free` for setup 3.
The portal's side is in `Tam-ma/tamma-desktop-web` `docs/TEST-SEATS.md`.

## What the kit stores

Made by the daemon for the bench data folder (`--home`):

| Where | What | Secret |
| --- | --- | --- |
| `<home>/brain/device.json` | device id and public key | no |
| OS keychain, service `app.tamma.desktop.brain` | the Ed25519 private key, made on this machine | yes |
| OS keychain, service `app.tamma.desktop.brain` | seat token and refresh value | yes |

The keychain items are scoped to the data folder (a hash of its path). They are
never written to a file: the bench machine needs a working OS keychain (the
macOS login keychain, Windows Credential Manager or the Secret Service). With
it locked or missing, `enroll` and `signin` fail with exit code 14
(`DECISION.KEYCHAIN_UNAVAILABLE`). A `brain/device.key` or `brain/session.dat`
left by an earlier build moves into the keychain the first time it is read and
is then deleted.

The daemon never writes the enrollment code to `<home>`. Delete the temporary
local code file once enrollment succeeds; a used code is worthless.

## Create a test seat (GitHub Actions)

Generate a one-time `tse_` enrollment code locally on the bench machine (32
random bytes encoded as 43 base64url characters, stored in a `0600` file) and
compute its lowercase 64-character hex SHA-256 digest without printing the
code. Only the SHA-256 digest is sent to GitHub — the plaintext code never
leaves the bench machine.

```sh
# 1. Generate a tse_<43 base64url chars> code into a new 0600 file and capture only its SHA-256 hex:
set -euo pipefail
umask 077
CODE_SHA256=$(node -e '
  const { randomBytes, createHash } = require("node:crypto");
  const { writeFileSync } = require("node:fs");
  const code = "tse_" + randomBytes(32).toString("base64url");
  writeFileSync("enrollment-code.txt", code, { mode: 0o600, flag: "wx" });
  process.stdout.write(createHash("sha256").update(code, "utf8").digest("hex"));
')

# 2. Dispatch "Make test seat" against main (production environment):
gh workflow run "Make test seat" \
  --repo Tam-ma/tamma-desktop-web \
  --ref main \
  -f label="bench-mac-1" \
  -f plan=paid \
  -f code_sha256="$CODE_SHA256"
```

Use `-f plan=paid` for setup 2 or `-f plan=free` for setup 3. Wait for the
workflow run to succeed — its job log and step summary print `account_id`,
`seat_id`, `plan`, and `expires_at_ms`. The enrollment code expires after 15
minutes and can be used only once. Keep `account_id` (`acct_...`) if you need
to change the seat's plan or revoke it later.

## Enroll the bench machine

Both setup 2 (paid) and setup 3 (free / Tamma AI Lite) require turning Tamma AI
on and accepting workflow consent — leaving `--tamma-ai off` disables all remote
Brain calls, including Lite. Running `brain-configure --tamma-ai on` and
`workflow-consent` before `unattended enroll` is the recommended order (for both
paid and free Lite seats) so enrollment registers the device immediately.

```sh
HOME_DIR=/path/to/bench-home        # new or empty
tamma --home "$HOME_DIR" unattended init
tamma --home "$HOME_DIR" unattended brain-configure --tamma-ai on   # required for both setup 2 (paid) and setup 3 (free / Lite)
tamma --home "$HOME_DIR" unattended workflow-consent                # required for both setup 2 and setup 3
# Pass the code through a file or stdin. Never as an argument or env variable.
tamma --home "$HOME_DIR" unattended enroll --code-file enrollment-code.txt --label "bench setup 2"
#   or: ... unattended enroll --code-stdin < enrollment-code.txt
rm -f enrollment-code.txt
```

`enroll` prints `signed_in`, `test_seat: true`, `seat_tier`,
`tamma_ai_enabled`, `device_registered` and `device_id`. With Tamma AI on it
also registers the device with the Brain.

Check later with `tamma --home "$HOME_DIR" --json ai status`: `signed_in`
true, `email` null, `seat_refreshable` true, and the expected `seat_tier`.

Remove `TAMMA_BORROWED_SEAT` from the kit. With it set, `enroll` is refused.

## Manage or revoke a test seat (GitHub Actions)

Use the **Manage test seat** workflow (`.github/workflows/manage-test-seat.yml`
in `Tam-ma/tamma-desktop-web`, `main` / `production`) to change an existing
seat's plan or revoke it permanently:

```sh
# Change plan (free | paid):
gh workflow run "Manage test seat" \
  --repo Tam-ma/tamma-desktop-web \
  --ref main \
  -f action=set-plan \
  -f account_id="acct_..." \
  -f plan=free

# Revoke for good (revokes D1 devices/codes/sessions and erases the seat in tamma-brain):
gh workflow run "Manage test seat" \
  --repo Tam-ma/tamma-desktop-web \
  --ref main \
  -f action=revoke \
  -f account_id="acct_..."
```

## Alternative: identity portal (`/admin`)

Platform admins (members of `ADMIN_EMAILS`; admin list membership is enough,
with no fresh sign-in step) can also create seats, change plans, issue a fresh
enrollment code for an existing seat, list seats, or revoke them from `/admin`
→ **Test seats** (or the `/api/v1/admin/test-seats` endpoints).

## Exit codes

- `0` signed in.
- `4` the code is malformed, unknown, used, expired or its seat is revoked.
  Generate a new code and run **Make test seat** again, or get a fresh code
  from `/admin`.
- `2` the code was given on the command line. It is not echoed.
- `9` not an unattended data folder, or setup is closed.
- `13` the identity portal could not be reached.
- `14` the OS keychain is locked or unavailable. The device key and seat are
  kept only there, so nothing is stored; unlock it (or set up the Secret
  Service) and run `enroll` again.

## How it works

- With the **Make test seat** workflow, the `tse_` code is generated on the
  bench machine and only its SHA-256 hex digest is registered in production D1.
- The daemon makes the device key pair locally. Enrolment sends the public key
  and a proof signed with the private key over the code. The portal binds the
  seat to that key.
- Each refresh sends a fresh proof. Without one the portal refuses a test
  seat's refresh. Refreshes are limited to one every 10 seconds.
- A test seat keeps one device. Enrolling again elsewhere revokes this one.
- When the seat is revoked, the next refresh and every Brain call fail. Make a
  new seat and enroll again.
- Agents cannot call `brain.auth.enroll_test_seat`. Only the CLI or Desktop can.
