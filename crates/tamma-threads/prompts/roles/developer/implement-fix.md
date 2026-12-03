---
variables: workItemJson, currentTask, issuesJson, evaluationSummary, repository, branch, attemptNumber, conventions
enableTools: true
maxTokens: 16384
version: 2
---
Fix the defect described below with the smallest change that resolves it. Leave unrelated code as it is.

[work_item]
{{workItemJson}}
[/work_item]

[current_task]
{{currentTask}}
[/current_task]

[failures]
{{issuesJson}}
[/failures]

[evaluation_summary]
{{evaluationSummary}}
[/evaluation_summary]

[run]
repository: {{repository}}
branch: {{branch}}
attempt: {{attemptNumber}}
[/run]

[conventions]
{{conventions}}
[/conventions]

The defect comes from whichever inputs are supplied: `[current_task]` is the planned fix, and `[failures]` with `[evaluation_summary]` are failing checks from a test or quality run. Fix each listed failure at its cause; do not weaken or delete a test to make it pass. When `[run]` gives an attempt number above 1, the earlier fix did not work, so find out why before you change more code.

Work in the checkout: read the code with your tools, edit the files in place, and run the project's build and tests. If you have no file-editing tool, output each changed file in full, after the first line of your report, as a fenced block whose info string is the file path.

Do not commit, push or open a pull request, and do not print secrets or environment variables. When the task cannot be done as described, stop and say why instead of changing something else.

Reply with a plain-text report. Its first line is one sentence, under 100 characters, that says what you fixed; it becomes the commit description. After it, list the files you changed, the commands you ran, and their results.

When the task or the instructions after it ask for a report file such as `.tamma/report.json`, also write that file in exactly the shape they give. The caller reads that file, not your reply.
