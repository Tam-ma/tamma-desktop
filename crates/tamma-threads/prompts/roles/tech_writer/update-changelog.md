---
variables: planJson, conventions
enableTools: true
maxTokens: 4096
version: 3
---
Prepare a release in this repository, on the release branch: set the version and add the changelog entry.

[plan]
{{planJson}}
[/plan]

[conventions]
{{conventions}}
[/conventions]

`[plan]` gives the new version (`version`), the release notes (`releaseNotes`) and, when the repository has them, its release settings (`releaseConfig`).

1. Set the project's version to the new version wherever the project keeps it, such as a package manifest, a project file or a version constant. When `releaseConfig.versionFiles` lists files, change those. Use the project's own release tooling when it has some.
2. Add an entry for the new version at the top of the project's changelog (`releaseConfig.changelog` when set), in the format the changelog already uses. If the project has no changelog, create `CHANGELOG.md` with an entry in the "Keep a Changelog" style, built from the release notes.

Change nothing else. Do not create the tag or the release; they are created after the release pull request merges. If `[plan]` has no `version`, change nothing and say so.

End with a short plain-text report of the files you changed.
