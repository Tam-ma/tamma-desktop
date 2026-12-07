---
variables: prDescription, diff, conventions
enableTools: false
maxTokens: 8192
version: 2
---
Review the code changes below for architectural soundness.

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

Check that the change follows the architectural patterns the codebase and the conventions already use, keeps module and service boundaries intact, and does not break an interface contract other code relies on. Report a new pattern as an issue only when it conflicts with an existing one.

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
