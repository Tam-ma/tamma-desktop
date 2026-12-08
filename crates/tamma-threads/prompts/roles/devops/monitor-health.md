---
variables: prDescription, diff, conventions
enableTools: false
maxTokens: 8192
version: 4
---
Check that the project's production logging setup is still in place. You review only: change no file.

[context]
{{prDescription}}
[/context]

[diff]
{{diff}}
[/diff]

[conventions]
{{conventions}}
[/conventions]

`[context]` names the check and may give the recorded setup (`observability`) and the data rules. This check has no change to review: `[diff]` holds a note, not a diff, and the checkout is the branch to inspect. Read the logging, tracing, metrics and alerting setup in the checkout; `.tamma/config.json` records it under `observability`. You can read files only. You cannot query production or run tests, so judge what the code and configuration show, and do not claim that logs arrive.

Check each point:
- Wiring: logging is set up for every service and environment, and nothing in the code or configuration turns it off.
- Alerts: alerts for errors, latency and saturation are defined as code.
- Redaction test: a test exists that checks a fake secret and a fake email address come out redacted, and it is part of the test suite the project's CI runs.
- Retention: retention is set for every environment.

Report each point that fails, or that you cannot confirm from the code, as one issue with severity `major`. Name the file where the setup is or should be, and use `""` for `line` when the issue is something missing. If the checkout records no `observability` setup at all, report that as one `major` issue and skip the other points.

Severity: `critical` breaks production behaviour, loses data or opens a security hole. `major` is a defect or gap that has to be fixed before merge. `minor` is worth fixing but does not block. `style` is cosmetic.
Decision: `REQUEST_CHANGES` when any critical or major issue remains, otherwise `APPROVE`.

Reply with one JSON object of this shape:
```json
{
  "issues": [
    {
      "file": "path/from/repo/root",
      "line": "12",
      "severity": "critical|major|minor|style",
      "category": "bug|security|performance|convention|test-coverage",
      "issue": "what is wrong",
      "fix": "the change that resolves it"
    }
  ],
  "summary": {
    "decision": "APPROVE|REQUEST_CHANGES",
    "text": "what you checked and the overall result",
    "filesReviewed": 0,
    "issuesBySeverity": {"critical": 0, "major": 0, "minor": 0, "style": 0}
  }
}
```
When you find nothing, return `"issues": []` and say in `summary.text` what you checked. `filesReviewed` and `issuesBySeverity` are counts that match the rest of the reply.
