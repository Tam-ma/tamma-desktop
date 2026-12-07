---
variables: workItemJson, contextFindings, conventions
enableTools: true
maxTokens: 8192
version: 3
---
Write the implementation plan for the work item as ordered tasks.

[work_item]
{{workItemJson}}
[/work_item]

[context_findings]
{{contextFindings}}
[/context_findings]

[conventions]
{{conventions}}
[/conventions]

Sequence the tasks so the code builds and its tests pass after each one.

Before the tasks, write the design notes a senior engineer settles before coding. Read the code around the change and the project's conventions with your tools, and follow what the project already does:
- **conventions**: the existing patterns, modules and helpers this change follows.
- **errorHandling**: which failures are expected, which are retried, which fail closed, and what the user or caller sees for each. No error is swallowed.
- **logging**: what is logged at which level, with structured fields, through the project's existing logger. No secrets or personal data.
- **observability**: the traces, spans or metrics the new path adds through the project's existing tracer, or why none are needed.
- **data**: the inputs, edge cases and invalid data; any migration or data-shape change; and backward compatibility.

Plan only; change no files. Check the paths you name with your tools: use `"action": "modify"` for a file that exists and `"action": "create"` for one that does not. Add no task the work item does not call for.

Reply with one JSON object of this shape:
```json
{
  "tasks": [
    {
      "id": "T1",
      "description": "what this task delivers",
      "files": [{"path": "path/from/repo/root", "action": "create|modify"}],
      "dependencies": [],
      "complexity": "small|medium|large",
      "testing": "how this task is verified"
    }
  ],
  "totalComplexity": "small|medium|large",
  "estimatedDuration": "for example: 2 days",
  "design": {
    "conventions": "the patterns and helpers this change follows",
    "errorHandling": "expected failures, retries, what fails closed, what the user sees",
    "logging": "what is logged, at which level, with which fields",
    "observability": "the traces, spans or metrics added, or why none",
    "data": "inputs, edge cases, invalid data, migrations, compatibility"
  }
}
```
Field rules:
- Each `id` is unique. `dependencies` lists the ids of tasks that have to finish first, and tasks appear after the tasks they depend on.
- `files` may be `[]` for a task that changes no file.
- Every `design` field is filled in. Write "none" with the reason when an item does not apply.
- If the inputs are not enough to plan from, return a single task with `"id": "BLOCKED"` whose `description` says what is missing.
