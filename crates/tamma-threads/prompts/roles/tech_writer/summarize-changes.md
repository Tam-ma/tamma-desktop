---
variables: issueNumber, issueTitle, planJson, changeSummary, testSummary, repository, branchName, baseBranch
enableTools: false
maxTokens: 2048
version: 2
---
Write the description of the pull request that merges `{{branchName}}` into `{{baseBranch}}` in {{repository}}. The pull request delivers issue {{issueNumber}}.

[issue_title]
{{issueTitle}}
[/issue_title]

[plan]
{{planJson}}
[/plan]

[change_summary]
{{changeSummary}}
[/change_summary]

[test_summary]
{{testSummary}}
[/test_summary]

Write for the reviewer: what the change does and why, then what was tested. Describe only changes that appear in `[change_summary]` and test results that appear in `[test_summary]`. When `[test_summary]` is empty, write "Not reported" under Testing instead of describing tests.

Reply with markdown only, with no code fence around it, in this structure:

## Summary
Two or three sentences: what changed and why, tied to the issue.

## Changes
- One bullet per change a reviewer has to look at, naming the file or component.

## Testing
- What was run and its result.

Closes #{{issueNumber}}
