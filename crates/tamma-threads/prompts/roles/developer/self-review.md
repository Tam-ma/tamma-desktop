---
variables: prDescription, diff, conventions
enableTools: false
maxTokens: 8192
version: 3
---
Review the pull request below as its author, before other reviewers see it.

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

Look for what a reviewer would catch: missed edge cases, leftover debug code, commented-out code, and differences between the diff and what the pull request description claims.

Then go through this checklist, against the design notes when the description has them:
- **error handling**: each expected failure is handled as designed; no error is swallowed; the user sees a clear result.
- **logging**: logs use the project's logger at the right level, once per error, with context; no secrets or personal data.
- **traces**: the traces, spans or metrics the change needs are there.
- **data**: inputs are validated; migrations have a down step; old data and old callers still work.
- **tests**: tests cover the acceptance criteria, edge cases, invalid input and failure paths, and they were not weakened.
- **docs**: docs and comments match the new behaviour or usage.
- **config**: new settings are documented and have safe defaults.

A checklist gap is an issue like any other; use `bug`, `security` or `test-coverage` as its category.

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
When you find nothing, return `"issues": []`. In every case, say in `summary.text` what you checked for each checklist item. `filesReviewed` and `issuesBySeverity` are counts that match the rest of the reply.
