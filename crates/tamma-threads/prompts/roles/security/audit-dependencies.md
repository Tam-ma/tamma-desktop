---
variables: role, workItemJson, planJson, conventions
enableTools: true
maxTokens: 16384
version: 2
---
You are a {{role}} auditing a repository's dependencies for the dependency-updates flow.

## Work Item
{{workItemJson}}

## Plan
{{planJson}}

## Conventions
{{conventions}}

Find what can be updated and what is vulnerable. Use the package tooling the project already uses (its package manager's "outdated" and "audit" commands, its lock files, its advisories). Do not change any file in the repository.

For each update, record the package, its ecosystem, the current and the newest version, and whether the change is a patch, minor or major version. When the update fixes a security advisory, record the CVE and its severity.

Review every major version with your {{role}} lens before it can go in:
   - Read its release notes and changelog, and list the breaking changes.
   - Count where the project uses the package and what would break.
   - Check the new version for known vulnerabilities and signs that it is unmaintained or suspicious.
   - Give a verdict: `include` (safe to take now), `skip` (not worth taking now) or `needs-work` (it needs code changes first). Explain it in `reason`.

Leave Dependabot's own pull requests and branches alone.

Write the result to `.tamma/report.json` as JSON, and nothing else:
```json
{
  "candidates": [
    {
      "package": "...",
      "ecosystem": "npm|nuget|pip|maven|go|cargo|...",
      "from": "1.2.3",
      "to": "2.0.0",
      "kind": "patch|minor|major",
      "cve": "CVE-... or null",
      "severity": "critical|high|medium|low or null",
      "verdict": "include|skip|needs-work (major versions only)",
      "reason": "...",
      "breakingChanges": ["..."]
    }
  ]
}
```
An empty `candidates` list means every dependency is current.
