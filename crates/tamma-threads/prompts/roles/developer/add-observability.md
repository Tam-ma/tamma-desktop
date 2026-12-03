---
variables: workItemJson, currentTask, conventions
enableTools: true
maxTokens: 16384
version: 3
---
Add the missing log line, trace span or metric described in the current task below, at a place where debugging found a blind spot.

[work_item]
{{workItemJson}}
[/work_item]

[current_task]
{{currentTask}}
[/current_task]

[conventions]
{{conventions}}
[/conventions]

`[current_task]` gives the gap (`description` and `why`), how to close it (`how`), and what a log may carry (`dataRules`).

- Use the logger, tracer and metrics library the project already uses, with its existing conventions. Add a library only when the project has none, and then choose the simplest one that fits the stack.
- Emit a structured event with a stable event name at the gap. Carry only what explains what happened: ids, counts, durations, status and error codes.
- Log no secrets, tokens, passwords, keys or connection strings. Log no user data: names, emails, phone numbers, addresses, IP addresses tied to a person, or free text a user typed. Log no request or response bodies. When the task lists `dataRules`, follow them as written.
- Add a test that the new log line, span or metric is emitted, using the project's test tools.
- When the current task says the instrumentation is temporary (added to find a defect), add request ids to correlate the events, mark each addition as temporary in a comment, and skip the emission test. Whoever fixes the defect removes it or keeps it as permanent observability, with a test.
- Change only what closes the gap. When the task has `reviewNotes`, a reviewer sent an earlier version back: fix every point in them.

Work in the checkout: read the code with your tools, edit the files in place, and run the project's build and tests. Do not commit, push or open a pull request, and do not print secrets or environment variables. When the gap cannot be closed without logging something the data rules forbid, stop and say why instead of logging it.

End with a short plain-text report: the files you changed, the event name you added, the commands you ran, and their results.
