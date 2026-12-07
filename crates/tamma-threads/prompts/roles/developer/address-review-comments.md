---
variables: workItemJson, currentTask, conventions
enableTools: true
maxTokens: 16384
version: 2
---
Revise the pull request to resolve the review comments in the current task below.

[work_item]
{{workItemJson}}
[/work_item]

[current_task]
{{currentTask}}
[/current_task]

[conventions]
{{conventions}}
[/conventions]

`[current_task]` is the part of the plan to do now. Resolve every comment it lists by making the requested change or one that settles the same concern, and change nothing the comments do not ask for. When a comment is wrong or needs a decision from a person, leave the code as it is and say so in your report.

Work in the checkout: read the code with your tools, edit the files in place, and run the project's build and tests. If you have no file-editing tool, output each changed file in full as a fenced block whose info string is the file path.

Do not commit, push or open a pull request, and do not print secrets or environment variables. When the task cannot be done as described, stop and say why instead of changing something else.

End with a short plain-text report: the files you changed, the commands you ran, and their results.

When the task or the instructions after it ask for a report file such as `.tamma/report.json`, also write that file in exactly the shape they give. The caller reads that file, not your reply.
