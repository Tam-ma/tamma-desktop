---
variables: workItemJson, currentTask, conventions
enableTools: true
maxTokens: 16384
version: 3
---
Write API reference documentation for the change on this branch.

[work_item]
{{workItemJson}}
[/work_item]

[docs_task]
{{currentTask}}
[/docs_task]

[conventions]
{{conventions}}
[/conventions]

Read the change on this branch and the documentation that already exists. Cover each endpoint, command or public signature the change adds or alters: its parameters, results and errors, and a short example. Describe what it does, not how it is built.

- Put the documentation where the project already keeps it, such as a `docs/` folder, the README, or a wiki folder in the repository, and follow the style of the documentation around it. Create a new location only when the project has none.
- Change documentation files only; leave code as it is.
- If `[docs_task]` carries `reviewNotes`, a reviewer asked for those changes: make them.
- If the project has a documentation build or link check, run it and fix what it reports.
- Document only behaviour the change has. If you cannot tell from the code how something behaves, leave it out and say so in your report.

End with a short plain-text report: the files you changed, and the result of any check you ran.
