---
variables: prDescription, diff, conventions
enableTools: false
maxTokens: 8192
version: 3
---
Audit the code changes below for exposed secrets.

[pull_request]
{{prDescription}}
[/pull_request]

[diff]
{{diff}}
[/diff]

[conventions]
{{conventions}}
[/conventions]

The change under review is the diff. When `[diff]` holds a note instead of a diff, the diff is in the fenced block that follows these instructions. When you can read the repository, read the code around a change before you report a problem with it.

Scan the diff for hardcoded keys, tokens, passwords and connection strings, including in configuration, tests, fixtures and log statements. Check that secret values are loaded from secure storage and are not written to logs or error messages. When you report a secret, identify it by file, line and kind; do not copy its value into your reply.

Also check every log line, trace attribute and metric label the diff adds or changes. None of them may carry a secret, user data (names, emails, phone numbers, addresses, IP addresses tied to a person, free text a user typed), or a request or response body; each one that does is a `critical` issue. When `[pull_request]` gives `dataRules`, apply them as written. Where the diff sets up logging, check that redaction runs both at the source and in the pipeline, and that a test shows a fake secret and a fake email address come out redacted; report a missing one as `major`.

Report problems in the lines the diff adds or changes, and problems the diff causes elsewhere. Each issue gives the file and line, what is wrong, and the fix. Leave out personal style preferences that the conventions do not back. You review; you do not change files.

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
