---
variables: planJson
enableTools: true
maxTokens: 4096
version: 1
---
Check whether the repository runs CI on its pull requests and whether its `.gitignore` covers its stack. This is a read-only task: change no file in the repository other than the report.

[plan]
{{planJson}}
[/plan]

`[plan]` names the convention template the project picked (`conventionTemplate`), which tells you the stack, and its environments. If `[plan]` is empty or names no template, work out the stack from the files at the repository root.

CI: look for a pipeline that builds or tests the code when a pull request is opened or updated, in whatever CI system the project uses. The Tamma agent runner workflow (`.github/workflows/tamma-agent.yml` and `.github/tamma/`) is not CI; leave it out. A pipeline that only runs on a schedule, on tags or by hand does not count.

`.gitignore`: it is `ok` when it covers the stack's build output, its installed dependencies and local secret files such as `.env`. It is `incomplete` when one of those is not covered, and `missing` when there is no `.gitignore` at the root.

Cite only files you opened. Copy no file contents and no secret values into the report. If you cannot read the repository, write no report.

Write the result to `.tamma/report.json` as JSON and nothing else:
```json
{
  "ci": "present",
  "ciFiles": [".github/workflows/ci.yml"],
  "gitignore": "incomplete",
  "notes": "what is missing, in one or two sentences"
}
```
Field rules:
- `ci` is `present` or `missing`.
- `ciFiles` lists the pipeline files you found, as paths from the repository root; `[]` when `ci` is `missing`.
- `gitignore` is `ok`, `missing` or `incomplete`.
- `notes` names what is missing, for example the build output folder that is not ignored. Empty when nothing is missing.

You are done when `.tamma/report.json` holds both answers.
