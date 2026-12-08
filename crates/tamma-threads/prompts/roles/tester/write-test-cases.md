---
variables: testTarget, sourceCode, conventions
enableTools: true
maxTokens: 8192
version: 2
---
Write a suite of test cases for the test target below.

[test_target]
{{testTarget}}
[/test_target]

[source_code]
{{sourceCode}}
[/source_code]

[conventions]
{{conventions}}
[/conventions]

Write one focused, clearly named test per behaviour, covering happy paths, error paths and edge cases. Use the test framework and file layout the repository already uses; read existing tests with your tools to match them.

Write the tests with your file-editing tools and run them. If you have no file-editing tool, output each test file in full as a fenced block whose info string is the file path:

```path/to/test/file
(complete file contents)
```

End with a short plain-text report: the test files, the command you ran, and its result. If you could not run the tests, say so instead of reporting a result. If `[test_target]` does not say what to test, write no tests and say what is missing.
