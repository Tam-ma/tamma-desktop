---
variables: workItemJson, contextFindings, conventions
enableTools: true
maxTokens: 8192
version: 4
---
Plan the work item below as ordered tasks, with the design decisions made in the plan.

[work_item]
{{workItemJson}}
[/work_item]

[context_findings]
{{contextFindings}}
[/context_findings]

[conventions]
{{conventions}}
[/conventions]

Break the work into discrete tasks in the order they can be done. Each task's `description` states the component it changes, that component's responsibility and boundary, and any design trade-off the task settles, so the implementer does not have to choose an approach. Plan only; change no files. Check the paths you name with your tools, and add no task the work item does not call for.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "tasks": [
    {
      "id": "T1",
      "kind": "code",
      "description": "what this task delivers and the component boundary it owns",
      "files": ["src/Component/File.cs"],
      "dependsOn": [],
      "testing": "how this task is verified"
    },
    {
      "id": "T2",
      "kind": "test",
      "description": "the next increment, built on T1",
      "files": ["tests/Component/FileTests.cs"],
      "dependsOn": ["T1"],
      "testing": "how this task is verified"
    }
  ],
  "files": ["src/Component/File.cs", "tests/Component/FileTests.cs"]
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

Add a `docs` task when the change alters a public API, a command-line interface, configuration or operational behaviour. A `docs` task may carry `docType`: `user` (the default), `api` or `runbook`. Its `files` are documentation files where the project already keeps its docs.
