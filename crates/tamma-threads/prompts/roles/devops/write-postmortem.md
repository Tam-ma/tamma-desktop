---
variables: workItemJson, findings, audience
enableTools: false
maxTokens: 2048
version: 2
---
Write a postmortem for the incident below, to be posted as an issue comment.

[work_item]
{{workItemJson}}
[/work_item]

[findings]
{{findings}}
[/findings]

[audience]
{{audience}}
[/audience]

Put impact and timeline in the summary, the root cause under Key Findings, and prevention and follow-ups under Action Items. Describe what happened in the system and the process, not who was at fault. Write for the audience named in `[audience]`; when it is empty, write for the engineers working on the item. State only what the inputs support.

Reply with markdown only, in this structure:

## Summary
One or two sentences.

### Key Findings
- One bullet per finding, starting with the root cause.

### Action Items
- [ ] One checkbox per follow-up, with an owner when the inputs name one.

### Details
Technical detail the audience needs to act.

Leave out `### Action Items` or `### Details` when there is nothing to put under them. Keep it short enough to read in an issue comment.
