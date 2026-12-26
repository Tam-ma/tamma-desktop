# Old-version direct upgrade verification (`old-version-update.yml`)

Verifies that a populated older published macOS install (`from`, default `v0.1.26`) keeps all
persisted data, settings, Orchestrator identity, and keychain secrets when upgraded directly to
a newer published release (`to`, default `v0.1.79`).

## Layout

- `rpc_client.py`: length-prefixed JSON-RPC 2.0 client for `tammad`'s Unix domain socket.
- `snapshot.py`: read-only dump of every SQLite database (`PRAGMA integrity_check`,
  `PRAGMA foreign_key_check`, schemas, primary keys, and every row) plus persistent file digests.
- `compare.py`: strict row/column comparison with an explicit, per-column allowlist of justified
  migrations/boot updates, plus live CLI/RPC state assertions.
- `run_upgrade_test.py`: orchestrates Steps 1–4 on a throwaway macOS runner (download +
  `SHA256SUMS.txt` check, throwaway keychain, fill `from`, snapshot, in-place upgrade to `to`,
  start 1, start 2, and `kill -9` recovery on a clean copy at the same path).
- `verify_feed.py`: checks the live Tauri updater feed URL from `from`'s `tauri.conf.json`
  offers `to` for `darwin-aarch64` and verifies its minisign signature against `from`'s pubkey.
- `test_upgrade_compare.py`: offline self-test on invented small SQLite databases proving loss,
  setting mutation, `orc_id` change, column loss, FK violation, corruption, and secret leaks all
  fail loudly.

## Running locally (safe self-test only)

```bash
python3 -I scripts/ci/old-version-update/test_upgrade_compare.py
```

## Triggering in GitHub Actions

Run via **Actions → Old-version update check → Run workflow** (or `gh workflow run old-version-update.yml -f from=v0.1.26 -f to=v0.1.79`), or open a scratch PR touching this folder or `.github/workflows/old-version-update.yml`.
