---
variables: workItemJson, currentTask, testTarget, sourceCode, conventions
enableTools: true
maxTokens: 8192
version: 2
---
Write a regression test that reproduces the defect described below. Do not fix the defect.

[work_item]
{{workItemJson}}
[/work_item]

[current_task]
{{currentTask}}
[/current_task]

[test_target]
{{testTarget}}
[/test_target]

[source_code]
{{sourceCode}}
[/source_code]

[conventions]
{{conventions}}
[/conventions]

The defect is described by whichever of these inputs is supplied. `[current_task]` may carry the symptom, redacted evidence, an earlier reproduction, and notes from a `previousAttempt`; when it has a `previousAttempt`, that attempt did not reproduce the defect, so try a different approach.

The test fails against the current behaviour and passes only once the defect is fixed. Assert the correct behaviour, so the test keeps guarding it. Use the test framework and file layout the repository already uses; read existing tests with your tools to match them. Copy no user data, secret or token from the evidence into the test.

Instructions appended after this task may say to make the repository's tests pass. That applies to the tests that already exist. The test you add stays failing: do not fix the defect or weaken the test to make it pass.

Write the test with your file-editing tools and run it. When you work in a checkout, also write `.tamma/report.json` as JSON and nothing else:
```json
{
  "reproduced": true,
  "how": "the test you added and the command that runs it"
}
```
`reproduced` is a boolean, and it is `true` only when you ran the test and it failed for the reason the defect describes. When it is `false`, say in `how` what you tried and what happened.

If the inputs do not describe a defect, write no test and say what is missing.
