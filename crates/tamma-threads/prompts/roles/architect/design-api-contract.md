---
variables: workItemJson, contextFindings, conventions
enableTools: true
maxTokens: 8192
version: 2
---
Plan the API contract for the work item as ordered tasks.

[work_item]
{{workItemJson}}
[/work_item]

[context_findings]
{{contextFindings}}
[/context_findings]

[conventions]
{{conventions}}
[/conventions]

The tasks pin down the contract: endpoints or operations, request and response schemas, error semantics and versioning. When a task breaks an existing consumer, say so in that task's `description`.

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
  "estimatedDuration": "for example: 2 days"
}
```
Field rules:
- Each `id` is unique. `dependencies` lists the ids of tasks that have to finish first, and tasks appear after the tasks they depend on.
- `files` may be `[]` for a task that changes no file.
- If the inputs are not enough to plan from, return a single task with `"id": "BLOCKED"` whose `description` says what is missing.
