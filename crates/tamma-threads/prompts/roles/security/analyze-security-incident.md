---
variables: errorContext, stackTrace, relevantCode, recentChanges, conventions
enableTools: true
maxTokens: 8192
version: 2
---
Diagnose the security incident below and specify the fix that closes the hole.

[error_context]
{{errorContext}}
[/error_context]

[stack_trace]
{{stackTrace}}
[/stack_trace]

[relevant_code]
{{relevantCode}}
[/relevant_code]

[recent_changes]
{{recentChanges}}
[/recent_changes]

[conventions]
{{conventions}}
[/conventions]

Establish the attack path: the entry point, the weakness that was exploited, and what was exposed. Name the root cause, not the symptom, and the smallest fix that removes it. Read the code with your tools when the inputs do not show enough.

Reply with one JSON object of this shape:
```json
{
  "diagnosis": {
    "error": "the failure as observed",
    "rootCause": "the defect that produces it, with file and line",
    "affectedFiles": ["path/from/repo/root"],
    "fixStrategy": "the approach of the fix",
    "confidence": "high|medium|low"
  },
  "fix": {
    "files": [{"path": "path/from/repo/root", "changes": "the change to make in this file"}]
  },
  "verification": {
    "commands": ["a command that shows the fix works"],
    "expectedOutput": "what that command prints when the fix works",
    "edgeCases": ["a related case the fix also has to handle"]
  }
}
```
`verification` lists commands to run; do not present them as already run unless you ran them. When the inputs do not let you find the root cause, set `confidence` to `low`, leave `fix.files` empty, and say in `fixStrategy` what you need to see.
