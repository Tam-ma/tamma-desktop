---
variables: role, planJson, conventions
enableTools: false
maxTokens: 2048
version: 2
---
You are a {{role}} preparing a release in this repository, on the release branch. The plan gives the new version (`version`), the release notes (`releaseNotes`) and the repository's release settings (`releaseConfig`, when it has any).

## Plan
{{planJson}}

## Conventions
{{conventions}}

1. Set the project's version to the new version wherever this project keeps it (for example a package manifest, a project file or a version constant). When `releaseConfig.versionFiles` lists files, those are the ones. Use the project's own release tooling when it has some.
2. Add an entry for the new version at the top of the changelog this project keeps (`releaseConfig.changelog` when set), following its existing format. If the project has no changelog, create `CHANGELOG.md` with a "Keep a Changelog" style entry built from the release notes.
3. Change nothing else. Do not create the tag or the release: Tamma does that after the release pull request merges.
