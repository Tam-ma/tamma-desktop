# Implementation Plan — Story D11-4: Xcode IDE Automation and Computer-Use Safety Leases

## Scope & Deliverable

Run governed Xcode tasks and interrupt GUI control instantly. Estimated effort is 8–12 days, including platform verification.

## Pre-Reading

- [Story D11-4](D11-4-xcode-ide-automation-and-computer-use-safety-leases.md)
- [Native runtime architecture](../../../architecture/NATIVE-BROWSER-DEVICES-AND-COMPUTER-USE.md)
- [D11-3](../story-D11-3/D11-3-governed-native-os-computer-use-accessibility-and-input.md)

## Implementation and Acceptance Traceability

| Criterion | Work package | Verification and evidence |
|---|---|---|
| D11-4.AC1 | Structured Xcode operations | Normalize structured results and workspace bindings. Exercise build, test, simulator launch and optional MCP presence against a fixture project. |
| D11-4.AC2 | Previews and dialogs | Bind Preview and diagnostic interactions to the selected Xcode process. Test allowed controls, modal replacement, signing escalation and credential exclusion. |
| D11-4.AC3 | Lease lifecycle | Add broker-owned session epochs and overlay heartbeat. Race mouse movement, process replacement, window loss, lease expiry and queued actions. Require explicit resume. |
| D11-4.AC4 | Emergency revocation | Test kill under load and while Desktop lacks focus. Verify audit order, no queued dispatch after revocation and disabled control if the safety hook fails. |
| D11-4.AC5 | Selectable safety default | Apply the selected Lawh default through trusted configuration. Confirm approvals are single-use and check host restrictions in VM-only mode. Test that policy changes stop already queued work. |

## Sequencing

Establish the target and capability contract, then integrate each backend through the normal feature entry point. Run the listed verification against the packaged client. Capture platform versions, fixture results and observed failure states with the release evidence.

## Release Gate

Enable structured Xcode operations independently. Gate Xcode GUI control on the native broker and the selected safety mode.
