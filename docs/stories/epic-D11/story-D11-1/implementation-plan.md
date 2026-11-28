# Implementation Plan — Story D11-1: Persistent Native Child Browser and External CDP Bridge

## Scope & Deliverable

Keep my test session in the Browser pane and optionally use my external browser. Estimated effort is 8–12 days, including platform verification.

## Pre-Reading

- [Story D11-1](D11-1-persistent-native-child-browser-and-external-cdp-bridge.md)
- [Native runtime architecture](../../../architecture/NATIVE-BROWSER-DEVICES-AND-COMPUTER-USE.md)
- [D10](../../epic-D10/README.md)

## Implementation and Acceptance Traceability

| Criterion | Work package | Verification and evidence |
|---|---|---|
| D11-1.AC1 | Native child lifecycle | Implement a UI-thread host adapter with bounds and focus updates. Test occlusion, high DPI, keyboard traversal and multi-monitor resize on each supported backend. |
| D11-1.AC2 | Profile continuity | Bind persistent stores before navigation. Test distinct accounts, simultaneous open, deletion while open, path validation and supported passkey sign-in on each engine. |
| D11-1.AC3 | Reading Room isolation | Build separate profile factories. Seed a preview cookie and attempt reader fetch, cookie writes, top navigation and bridge calls using the D10 hostile fixtures. |
| D11-1.AC4 | External browser | Separate open from attach, scope CDP or extension traffic to the selected tab and test grant revocation, default-profile debug refusal and Safari capability reporting. |
| D11-1.AC5 | Preview tools | Normalize capability results and invalidate refs on navigation. Run fixture tests for stale refs, redaction, unsupported overrides, recording lifecycle and origin changes. |

## Sequencing

Establish the target and capability contract, then integrate each backend through the normal feature entry point. Run the listed verification against the packaged client. Capture platform versions, fixture results and observed failure states with the release evidence.

## Release Gate

Release the in-app backend only after profile isolation and Reading Room checks pass on the host. Keep unsupported attachment capabilities disabled independently.
