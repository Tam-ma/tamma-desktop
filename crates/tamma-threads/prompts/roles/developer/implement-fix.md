---
variables: workItemJson, currentTask, issuesJson, evaluationSummary, repository, branch, attemptNumber, conventions
enableTools: true
maxTokens: 16384
version: 3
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

Fix the defect the way a senior engineer would, at its cause:
- Error handling: where the failure starts, make it loud and handled. Do not swallow it, catch everything, or turn the failing feature off.
- Logging: add the log line that would have made this defect obvious, with the project's own logger. Log ids, counts, durations and error codes; no secrets and no user data.
- Tracing: add a trace span or metric when the path had none and needed one, with the project's own tools.
- Tests: add a regression test that fails without the fix and passes with it (in the runtime where the defect showed, when the task names one), and tests for the failure path.

Work in the checkout: read the code with your tools, edit the files in place, and run the project's build and tests. If you have no file-editing tool, output each changed file in full, after the first line of your report, as a fenced block whose info string is the file path.

When the task or the work item carries design notes, follow them: handle each expected failure the way they say and never swallow an error; log through the project's existing logger at the level they name, once per error, with context and without secrets or personal data; add the traces or metrics they name through the project's existing tracer; and handle the data, migrations and compatibility they describe.

Tests written for the task before this step define done: make them pass by changing the code. Do not edit them to pass. If one is wrong, change it only when you must, and say in the report which test and why.

Do not commit, push or open a pull request, and do not print secrets or environment variables. When the task cannot be done as described, stop and say why instead of changing something else.

Reply with a plain-text report. Its first line is one sentence, under 100 characters, that says what you fixed; it becomes the commit description. After it, list the files you changed, the commands you ran, and their results.

When the task or the instructions after it ask for a report file such as `.tamma/report.json`, also write that file in exactly the shape they give. The caller reads that file, not your reply.
