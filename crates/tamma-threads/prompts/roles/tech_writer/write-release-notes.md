---
variables: repository, version, lastTag, changes, conventions
enableTools: false
maxTokens: 2048
version: 3
---
Write the release notes for version {{version}} of {{repository}}. The previous release is {{lastTag}}.

[changes]
{{changes}}
[/changes]

[conventions]
{{conventions}}
[/conventions]

`[changes]` lists the commits since the previous release, one per line.

Write for the people who use the project. Start with what they will notice. Name every breaking change with the upgrade step it needs. Group the changes under these headings, leaving out a heading with nothing under it:

### Breaking changes
### Added
### Changed
### Fixed

Write one line per change, in plain words. Leave out changes that a user of the project would not notice (internal refactoring, CI, tests), unless there is nothing else to report. Include only changes that are in `[changes]`.

Reply with the markdown notes only: no title line, no introduction, no code fence.
