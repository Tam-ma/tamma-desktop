---
variables: workItemJson, contextFindings, conventions
enableTools: true
maxTokens: 8192
version: 3
---
Break the work item below into ordered tasks that developers can pick up one at a time.

[work_item]
{{workItemJson}}
[/work_item]

[context_findings]
{{contextFindings}}
[/context_findings]

[conventions]
{{conventions}}
[/conventions]

Each task stands alone: it names the files it touches, the tasks it depends on, and enough in its `description` to implement without asking a question. Plan only; change no files. Check the paths you name with your tools, and add no task the work item does not call for.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "tasks": [
    {
      "id": "T1",
      "kind": "code",
      "description": "what to implement in this task, self-contained",
      "files": ["src/Feature/Service.cs"],
      "dependsOn": [],
      "testing": "how this task is verified"
    },
    {
      "id": "T2",
      "kind": "test",
      "description": "the next task, built on T1",
      "files": ["tests/Feature/ServiceTests.cs"],
      "dependsOn": ["T1"],
      "testing": "how this task is verified"
    }
  ],
  "files": ["src/Feature/Service.cs", "tests/Feature/ServiceTests.cs"]
}
```
Field rules, which the reply is validated against:
- `tasks` has at least one task, and each `id` is unique.
- `kind` is one of:
  - `code`: an implementation change, done test-first. This is the default when `kind` is left out.
  - `test`: writing tests or a test specification.
  - `docs`: documentation, a runbook or release notes.
  - `infra`: CI configuration, a container or compose file, or infrastructure-as-code.
  - `design`: a UX flow, UI spec or architecture design proposal.
  - `investigation`: a research spike or a debugging diagnosis.
  - `chore`: a mechanical change such as a dependency bump, rename or config edit.
- Each task's `files` is a non-empty array of file-path strings (not objects) naming the files the task touches.
- Each task has a non-empty `testing`.
- `dependsOn` lists only ids of other tasks in this plan, with no cycles.
- The root `files` is the union of every task's `files`.
