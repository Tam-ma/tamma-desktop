# Implementation Plan — Story D11-2: Embedded iOS Screen Capture and Android scrcpy Simulators

## Scope & Deliverable

Operate my chosen simulator or handset in the Desktop pane. Estimated effort is 12–18 days, including platform verification.

## Pre-Reading

- [Story D11-2](D11-2-embedded-ios-screen-capture-and-android-scrcpy-simulators.md)
- [Native runtime architecture](../../../architecture/NATIVE-BROWSER-DEVICES-AND-COMPUTER-USE.md)
- [D9](../../epic-D9/README.md)

## Implementation and Acceptance Traceability

| Criterion | Work package | Verification and evidence |
|---|---|---|
| D11-2.AC1 | Local iOS | Bind UDID to a verified capture window and import IOSurface frames. Validate gestures separately from simctl lifecycle. Test capture denial, hidden window, pop-out and Xcode-version compatibility. |
| D11-2.AC2 | Remote iOS | Pair a host identity and negotiate capabilities. Use bounded compressed transport and revoke generations on link loss. Test host key mismatch, missing session and reconnection. |
| D11-2.AC3 | Android transport | Pin the scrcpy protocol and adb serial. Negotiate H.264/AV1 and use a latest-frame buffer. Verify codec downgrade, serial replacement, rotation and reconnect. |
| D11-2.AC4 | Device tools | Register list/open/snapshot/tap/swipe/type/deep-link/screenshot/record and handoff. Reject stale geometry and unauthorized child calls; race human takeover against queued taps. |
| D11-2.AC5 | Performance evidence | Run sustained motion fixtures, report presented fps, dropped frames, frame age, glass-to-glass and input-to-visible latency, with separate SSH results. |

## Sequencing

Establish the target and capability contract, then integrate each backend through the normal feature entry point. Run the listed verification against the packaged client. Capture platform versions, fixture results and observed failure states with the release evidence.

## Release Gate

Qualify each host/backend pair independently. Retain device selection and read-only failure state if streaming or input permission disappears.
