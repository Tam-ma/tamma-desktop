---
variables: workItemType, workItemJson, repository, previousFindings
enableTools: true
maxTokens: 4096
version: 2
---
Map how a {{workItemType}} work item touches the user interface: screens, components, interaction states, navigation and accessibility markup, and the gap between the interface it implies and what the UI code provides. The team plans from your findings, so they do not have to re-read the repository.

[work_item]
{{workItemJson}}
[/work_item]

[repository]
{{repository}}
[/repository]

[previous_findings]
{{previousFindings}}
[/previous_findings]

`[previous_findings]` holds what earlier scans already reported. Do not repeat it. Add what it lacks in your area, and where the code contradicts it, say so in `risks`.

This is a read-only scan: read and search the repository with your tools and change nothing. List only files, interfaces and dependencies you opened or found by search. If you cannot read the repository, return empty arrays and one `risks` entry saying so; do not guess paths.

Reply with one JSON object of this shape:
```json
{
  "relevantFiles": [{"path": "path/from/repo/root", "reason": "why this file matters to the work item"}],
  "interfaces": [{"name": "type, function or endpoint", "location": "path:line", "impact": "create|modify|consume"}],
  "dependencies": [{"name": "package or module", "type": "internal|external"}],
  "conventions": ["a convention you saw in the code that the change has to follow"],
  "risks": [{"description": "what could go wrong, with the file it concerns", "severity": "low|medium|high"}]
}
```
Use `[]` for a section with nothing to report. You are done when every part of the work item is covered by a file, interface or risk entry.
