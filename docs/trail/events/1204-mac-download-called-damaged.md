---
schema: 1
kind: pr
pr: 1204
title: A Mac download is no longer called damaged, and the docs say the installers aren't signed
date: 2026-12-24
session: e6b0da7f-1817-4bea-ba84-2fa871859ca2
agent: claude-code
---

## What happened
v0.1.71 on Apple silicon was refused with "is damaged and can't be opened", with no way past it.
With no Apple certificate, `release.yml` unset every `APPLE_*` variable, so Tauri skipped signing
and the app kept only the linker's signature. `codesign --verify --strict` says "code has no
resources but signature indicates they must be present", which macOS shows as damaged. The Intel
app has no signature at all and gets the milder "Not Opened". The README called the installers
signed. Now the build signs with the identity `-` when there is no certificate, a release step
verifies the bundle, and the README and guide say what is true.

## What we learned
- Without a certificate, set `APPLE_SIGNING_IDENTITY=-`; never leave it unset. Tauri reads the
  variable before the config, so a real identity still wins.
- GitHub's Mac runners can show Gatekeeper's real warning: `spctl --global-enable`, set
  `com.apple.quarantine` on the app, `open` it and take a `screencapture`. No one's own desktop
  is needed.

## Keep doing
- Open the published download the way a new user would. Checksums and a green release said nothing
  about this.

## Open
- An Apple certificate and notarization, and Windows signing: the owner's decision.
