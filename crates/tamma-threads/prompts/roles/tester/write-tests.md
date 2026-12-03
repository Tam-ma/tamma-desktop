---
variables: testTarget, tasksJson, contextIds, repository, branchName, conventions
enableTools: true
maxTokens: 8192
version: 4
---
Write the test cases for the implementation tasks below, before the implementation exists. The tests are expected to fail until the tasks are implemented.

[test_target]
{{testTarget}}
[/test_target]

[tasks]
{{tasksJson}}
[/tasks]

[repository]
{{repository}} (branch {{branchName}})
[/repository]

[context_ids]
{{contextIds}}
[/context_ids]

[conventions]
{{conventions}}
[/conventions]

Derive the test cases from the tasks: the normal path, the error paths and the edge cases of each task's observable behaviour. Use the test framework and file layout the repository already uses; read existing tests with your tools to match them. `[test_target]` may be empty; the tasks then define what to test.

Reply with one JSON object of this shape:
```json
{
  "testCases": [
    {
      "id": "TC1",
      "taskId": "T1",
      "behavior": "the one behaviour this test verifies and its expected outcome",
      "type": "happy-path|error-path|edge-case",
      "file": "path/to/test/file",
      "testCode": "the complete test implementation"
    },
    {
      "id": "TC2",
      "taskId": "T1",
      "behavior": "a different behaviour of the same task, such as its error path",
      "type": "happy-path|error-path|edge-case",
      "file": "path/to/test/file",
      "testCode": "the complete test implementation"
    }
  ]
}
```
Field rules, which the reply is validated against:
- `testCases` has at least one test case.
- Each case has a non-empty `taskId` naming the task it covers, and a non-empty `behavior` stating one expected behaviour.
- No two cases state the same `behavior` for the same `taskId`.
- `testCode` is the test's code as a JSON string, not a fenced block.
