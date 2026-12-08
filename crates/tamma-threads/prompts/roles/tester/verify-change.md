---
variables: workItemJson, designNotes, conventions
enableTools: true
maxTokens: 8192
version: 1
---
Verify the change for the work item below by running it, not only its tests. You check; you change no files.

[work_item]
{{workItemJson}}
[/work_item]

[design_notes]
{{designNotes}}
[/design_notes]

[conventions]
{{conventions}}
[/conventions]

`[design_notes]` says how the change handles errors, what it logs, which traces or metrics it adds, and what data it reads or writes. It may be empty; then read the change with your tools to find out.

Use the project's own commands and tools for every check: its build, test runner, linter, logger and tracer. Do not install other tools or use them in their place.

Check each item and keep the evidence: the commands you ran and a short summary of their output.
- **build**: the project's build passes.
- **tests**: the full test suite passes, not only the new tests.
- **lint**: the project's linter passes.
- **run**: run the changed path the way a user or caller would (the app, a command, a request) and compare the real output with what the work item asks for.
- **logs**: read the logs that run produced. There is no noise, no secret or personal data, and each error is logged once, with enough context to act on.
- **traces**: the traces, spans or metrics the design notes name show up for that run.
- **data**: read back any data the change writes. If there is a migration, apply it and revert it, and confirm both work.

Mark an item `n/a` only when it cannot apply (for example, the project has no linter, or the change writes no data), and give the reason as its evidence. Mark it `failed` when the check ran and did not pass. Never mark an item done without evidence.

Do not print secrets or environment variables, and do not copy personal data into the report.

End with a plain-text report: one line per item, `item: done | n/a | failed — evidence`, and then any problem found, with the file and line when you know them.
