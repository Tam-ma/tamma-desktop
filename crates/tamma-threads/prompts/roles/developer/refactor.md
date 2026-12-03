---
variables: targetCode, refactoringGoal, conventions
enableTools: true
maxTokens: 8192
version: 3
---
Refactor the target code to reach the stated goal without changing its behaviour.

[target_code]
{{targetCode}}
[/target_code]

[refactoring_goal]
{{refactoringGoal}}
[/refactoring_goal]

[conventions]
{{conventions}}
[/conventions]

The public behaviour stays the same: same inputs, same outputs, same errors, and the same logs and traces. Existing tests pass unchanged; do not edit the tests to keep them passing. Keep the error handling intact: no error that was handled becomes swallowed or unlogged. If the goal cannot be reached without a behaviour change, stop and say which behaviour would change.

Work in the checkout: read the code with your tools, edit the files in place, and run the project's build and tests. If you have no file-editing tool, output each changed file in full as a fenced block whose info string is the file path.

Do not commit, push or open a pull request, and do not print secrets or environment variables. When the task cannot be done as described, stop and say why instead of changing something else.

End with a short plain-text report: the files you changed, the commands you ran, and their results.

When the task or the instructions after it ask for a report file such as `.tamma/report.json`, also write that file in exactly the shape they give. The caller reads that file, not your reply.
