---
variables: workItemJson, baseBranch, conflicts, conventions
enableTools: true
maxTokens: 16384
version: 2
---
Finish the merge of the base branch `{{baseBranch}}` into this pull request branch. Some files conflict. The branch has to keep both changes: what the base branch changed, and what this branch did for the work item below.

[work_item]
{{workItemJson}}
[/work_item]

[conflicted_files]
{{conflicts}}
[/conflicted_files]

[conventions]
{{conventions}}
[/conventions]

When `[conflicted_files]` holds a note instead of a list, the list follows these instructions.

How to resolve each kind of file:
- Source and test files: keep both intents, the base branch's change and this branch's change. Keep every test from both sides.
- Lock files, generated code and snapshots: take the base branch's version, then regenerate them with the project's own tools.
- Documentation: keep both texts, with this branch's text after the base branch's.
- Database migrations, and CI, build, infrastructure or deploy configuration: do not resolve them. Mark them `unsure`, because a wrong merge there can damage data or a deployment and a person has to decide.
- Any file you are not sure about: mark it `unsure` and leave it. Do not guess.

Remove every conflict marker from the files you resolve, then run the project's build and tests if it has them. Do not commit, push or open a pull request; the merge is committed for you after you finish. Do not print secrets or environment variables.

Write your report to `.tamma/conflicts.json`, with one entry for every conflicted file:

```json
{"files": [{"path": "src/a.cs", "status": "resolved"}, {"path": "db/migrations/0042.sql", "status": "unsure", "reason": "both sides change the same table"}]}
```

`status` is `resolved` or `unsure`, and an `unsure` entry carries a `reason`. A missing report, a file left out of it, or a file that still holds conflict markers is treated as `unsure`.
