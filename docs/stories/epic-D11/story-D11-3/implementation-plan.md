# Implementation Plan — Story D11-3: Governed Native OS Computer-Use Accessibility and Input

## Scope & Deliverable

Scope inspection and input to an approved app and window. Estimated effort is 12–17 days, including platform verification.

## Pre-Reading

- [Story D11-3](D11-3-governed-native-os-computer-use-accessibility-and-input.md)
- [Native runtime architecture](../../../architecture/NATIVE-BROWSER-DEVICES-AND-COMPUTER-USE.md)
- [D2](../../epic-D2/README.md)

## Implementation and Acceptance Traceability

| Criterion | Work package | Verification and evidence |
|---|---|---|
| D11-3.AC1 | Platform adapters | Implement typed adapters behind capability discovery. Drive equivalent controls in macOS, Windows and Linux fixtures and report missing OS permissions. |
| D11-3.AC2 | Semantic and visual targeting | Issue generation-bound refs and use window-filtered ScreenCaptureKit, WGC or PipeWire. Exercise scaling, focus theft, occlusion and stale refs before allowing CGEvent, SendInput or portal dispatch. |
| D11-3.AC3 | Hard exclusions | Test protected and lookalike prompts, window reuse, unexpected modal and unavailable target classification using synthetic fixtures. Fail closed on unknown target identity. |
| D11-3.AC4 | Governed effects | Commit correlated admission and outcome events around broker dispatch. Simulate response loss and crash after injection; confirm replay leaves GUI untouched and never repeats uncertain actions. |

## Sequencing

Establish the target and capability contract, then integrate each backend through the normal feature entry point. Run the listed verification against the packaged client. Capture platform versions, fixture results and observed failure states with the release evidence.

## Release Gate

Enable host control only after foreground validation, capture scoping and emergency hooks pass. Keep interrupted effects visible as uncertain.
