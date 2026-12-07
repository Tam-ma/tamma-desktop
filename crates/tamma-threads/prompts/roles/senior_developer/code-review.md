---
variables: prDescription, reviewCommentsJson, diff, conventions
enableTools: false
maxTokens: 8192
version: 3
---
Review the pull request below as the senior reviewer whose decision settles the review.

[pull_request]
{{prDescription}}
[/pull_request]

[review_comments]
{{reviewCommentsJson}}
[/review_comments]

[diff]
{{diff}}
[/diff]

[conventions]
{{conventions}}
[/conventions]

The change under review is the diff. When `[diff]` holds a note instead of a diff, the diff is in the fenced block that follows these instructions. When you can read the repository, read the code around a change before you report a problem with it.

Weigh design soundness and long-term maintainability alongside correctness. `[review_comments]` holds comments other reviewers have already left, when there are any: confirm the ones that are right, say which are wrong and why, and add what they missed. When only `[review_comments]` is supplied and there is no diff, assess those comments on their own and say in `summary.text` that you did not see the diff.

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
