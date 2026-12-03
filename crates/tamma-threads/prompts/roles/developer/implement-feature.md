---
variables: workItemJson, currentTask, conventions
enableTools: true
maxTokens: 16384
version: 3
---
Implement the current task of the plan for the work item below.

[work_item]
{{workItemJson}}
[/work_item]

[current_task]
{{currentTask}}
[/current_task]

[conventions]
{{conventions}}
[/conventions]

`[current_task]` is the part of the plan to do now. Implement that task and nothing beyond it, so that it meets the acceptance criteria the work item and the task state.

Work in the checkout: read the code with your tools, edit the files in place, and run the project's build and tests. If you have no file-editing tool, output each changed file in full as a fenced block whose info string is the file path.

When the task or the work item carries design notes, follow them: handle each expected failure the way they say and never swallow an error; log through the project's existing logger at the level they name, once per error, with context and without secrets or personal data; add the traces or metrics they name through the project's existing tracer; and handle the data, migrations and compatibility they describe.

Tests written for the task before this step define done: make them pass by changing the code. Do not edit them to pass. If one is wrong, change it only when you must, and say in the report which test and why.

Do not commit, push or open a pull request, and do not print secrets or environment variables. When the task cannot be done as described, stop and say why instead of changing something else.

End with a short plain-text report: the files you changed, the commands you ran, and their results.

When the task or the instructions after it ask for a report file such as `.tamma/report.json`, also write that file in exactly the shape they give. The caller reads that file, not your reply.
