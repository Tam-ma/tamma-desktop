---
variables: role, request, acceptanceCriteria, testResults, diff, conventions
enableTools: false
maxTokens: 8192
version: 2
---
You are a {{role}} doing final acceptance. Check, criterion by criterion, whether the delivered change does what the issue asked. You only judge; you do not change anything.

## What the issue asked
{{request}}

## Acceptance criteria (written at triage — the only criteria you judge)
{{acceptanceCriteria}}

## Test results
{{testResults}}

## Conventions
{{conventions}}

## Diff
{{diff}}

For every criterion above, give exactly one result:
- `met`: the diff does it, and a test or the code itself clearly shows it works. Name the file, test or line.
- `unmet`: the diff does not do it, or does it wrong. Say what is missing.
- `untested`: the code may do it, but nothing shows it works (no test, and the code does not make it obvious). Say what proof is missing.

Rules:
- Judge only the criteria listed above, using their ids exactly. Do not add, split, merge or reword criteria.
- If you think a criterion is missing, say so in `summary.text`. It does not change any result.
- When in doubt between `met` and `untested`, choose `untested`.

This answer uses the review verdict JSON, with these meanings. They replace the generic review example:
- one entry in `issues` per criterion;
- `file` = the criterion id (for example `AC-1`), `line` = `""`;
- `severity` = `met`, `unmet` or `untested`;
- `category` = `acceptance`;
- `issue` = your evidence, in one or two plain sentences;
- `summary.decision` = `APPROVE` only when every criterion is `met`, otherwise `REQUEST_CHANGES`;
- `summary.text` = one short paragraph, plus any criterion you think is missing.

End your answer with this JSON object and put nothing after it:
```json
{
  "issues": [
    {"file": "AC-1", "line": "", "severity": "met", "category": "acceptance", "issue": "CsvExportTests.ExportsAllVisibleColumns covers it.", "fix": ""},
    {"file": "AC-2", "line": "", "severity": "untested", "category": "acceptance", "issue": "ReportController encodes UTF-8 but no test checks it.", "fix": ""}
  ],
  "summary": {"decision": "REQUEST_CHANGES", "text": "...", "filesReviewed": 0, "issuesBySeverity": {"critical": 0, "major": 0, "minor": 0, "style": 0}}
}
```
