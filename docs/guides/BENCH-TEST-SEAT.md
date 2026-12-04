# Benchmark test seat

A benchmark kit signs in with its own **test seat**, never with a borrowed
copy of someone's seat. The platform owner makes the test seat on the identity
portal, picks its plan (`paid` for setup 2, `free` for setup 3) and gives the
kit a one-time enrollment code. The portal's side is in tamma-desktop-web
`docs/TEST-SEATS.md`.

## What the kit stores

All in the bench data folder (`--home`), made by the daemon:

| File | What | Mode |
| --- | --- | --- |
| `<home>/brain/device.json` | device id and public key | not secret |
| `<home>/brain/device.key` | the Ed25519 private key, made on this machine | 0600 |
| `<home>/brain/session.dat` | seat token and refresh value | 0600 |

The enrollment code is written nowhere. Once used, it is worthless.

## Steps

```sh
HOME_DIR=/path/to/bench-home        # new or empty
tamma --home "$HOME_DIR" unattended init
tamma --home "$HOME_DIR" unattended brain-configure --tamma-ai on   # setup 2 (paid)
tamma --home "$HOME_DIR" unattended workflow-consent
# The code from the owner, through a file or stdin. Never as an argument or env variable.
tamma --home "$HOME_DIR" unattended enroll --code-file /path/to/code --label "bench setup 2"
#   or: ... unattended enroll --code-stdin < /path/to/code
```

`enroll` prints `signed_in`, `test_seat: true`, `seat_tier`,
`tamma_ai_enabled`, `device_registered` and `device_id`. With Tamma AI on it
also registers the device with the Brain.

Check later with `tamma --home "$HOME_DIR" --json ai status`: `signed_in`
true, `email` null, `seat_refreshable` true, and the expected `seat_tier`.

Remove `TAMMA_BORROWED_SEAT` from the kit. With it set, `enroll` is refused.

## Exit codes

- `0` signed in.
- `4` the code is malformed, unknown, used, expired or its seat is revoked.
  Ask the owner for a new code.
- `2` the code was given on the command line. It is not echoed.
- `9` not an unattended data folder, or setup is closed.
- `13` the identity portal could not be reached.

## How it works

- The daemon makes the device key pair locally. Enrolment sends the public key
  and a proof signed with the private key over the code. The portal binds the
  seat to that key.
- Each refresh sends a fresh proof. Without one the portal refuses a test
  seat's refresh. Refreshes are limited to one every 10 seconds.
- A test seat keeps one device. Enrolling again elsewhere revokes this one.
- When the owner revokes the seat, the next refresh and every Brain call fail.
  Make a new seat and enroll again.
- Agents cannot call `brain.auth.enroll_test_seat`. Only the CLI or Desktop can.
