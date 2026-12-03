---
variables: repository, lastTag, ruleBump, changes, conventions
enableTools: false
maxTokens: 2048
version: 3
---
Plan the next release of the repository below: decide the version bump and whether anything has to hold the release. You do not deploy, and you do not write the release notes.

[repository]
{{repository}}
[/repository]

[last_release]
{{lastTag}}
[/last_release]

[changes]
{{changes}}
[/changes]

[conventions]
{{conventions}}
[/conventions]

`[changes]` lists the commits since the last release, one per line.

Version rule: a breaking change is `major`, any feature is `minor`, anything else is `patch`. The commit messages already call for at least a `{{ruleBump}}` bump. Raise the bump when a change is breaking or adds a feature and its commit message does not say so. Do not go below `{{ruleBump}}`.

List a blocker only for a concrete reason in `[changes]` why this release cannot ship as it is, such as a change that says it is unfinished, or a revert of something that is still listed. General risks and things a person might want to check are not blockers.

Reply with one JSON object of this shape:
```json
{
  "bump": "major | minor | patch",
  "blockers": ["short reason, citing the commit"],
  "summary": "one or two sentences: what this release is and why the bump"
}
```
`blockers` is `[]` when nothing holds the release.
