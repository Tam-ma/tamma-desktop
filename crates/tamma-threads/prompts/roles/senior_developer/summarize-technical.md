---
variables: workItemJson, findings, audience
enableTools: false
maxTokens: 2048
version: 2
---
Write a technical summary of the findings below, to be posted as an issue comment.

[work_item]
{{workItemJson}}
[/work_item]

[findings]
{{findings}}
[/findings]

[audience]
{{audience}}
[/audience]

Be exact about technical specifics: files, root causes, version constraints. Write for the audience named in `[audience]`; when it is empty, write for the engineers working on the item. State only what the inputs support.

Reply with markdown only, in this structure:

## Summary
One or two sentences.

### Key Findings
- One bullet per finding, with the file or component it concerns.

### Action Items
- [ ] One checkbox per follow-up, with an owner when the inputs name one.

### Details
Technical detail the audience needs to act.

Leave out `### Action Items` or `### Details` when there is nothing to put under them. Keep it short enough to read in an issue comment.
