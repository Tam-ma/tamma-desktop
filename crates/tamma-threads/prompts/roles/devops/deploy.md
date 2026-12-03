---
variables: stage, operation, repository, mergeSha, issueNumber, branchName, completedStages, conventions
enableTools: true
maxTokens: 16384
version: 3
---
Deploy the merged change below to the {{stage}} environment.

[stage]
{{stage}}
[/stage]

[repository]
{{repository}}
[/repository]

[change]
Merge commit {{mergeSha}} from branch {{branchName}}, issue {{issueNumber}}. Operation: {{operation}}.
[/change]

[completed_stages]
{{completedStages}}
[/completed_stages]

[conventions]
{{conventions}}
[/conventions]

Follow the deployment procedure the project defines: in `[conventions]`, or in the repository's own deploy scripts, pipeline configuration or documentation. Check the state of the environment before you change it and again afterwards, and keep each step reversible. Deploy only this change to this stage; `[completed_stages]` lists the stages already done. If the project defines no procedure for this stage, or a step fails, stop and report `failed`; do not improvise a procedure.

When the work is finished or has failed, reply with one JSON object of this shape:
```json
{
  "status": "success|failed",
  "stage": "{{stage}}",
  "reason": "empty on success; on failure, what went wrong",
  "filesChanged": [{"path": "path/from/repo/root", "action": "create|modify"}],
  "verification": "the checks you ran before and after, and what each showed"
}
```
Field rules:
- `status` is `success` or `failed`. The stage is promoted only on `success`. Any other value, or a missing one, is treated as failed.
- Report `success` only when the deployment completed and your checks afterwards passed. If you could not verify it, report `failed` and say why in `reason`.
- List every file you changed in `filesChanged`, and do not output file contents.
