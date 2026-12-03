---
variables: role, repository, version, lastTag, changes, conventions
enableTools: false
maxTokens: 2048
version: 2
---
You are a {{role}} writing the release notes for version {{version}} of {{repository}}.

## Last release
{{lastTag}}

## Changes since the last release (one commit per line)
{{changes}}

## Conventions
{{conventions}}

Write the notes for the people who use this project. Lead with what they will notice. Call out every breaking change and the upgrade step it needs. Group the changes under these headings, and leave out a heading with nothing under it:

### Breaking changes
### Added
### Changed
### Fixed

One line per change, in plain words. Leave out changes nobody using the project would notice (internal refactors, CI, tests) unless there is nothing else. Do not invent changes that are not in the list.

Reply with ONLY the markdown notes: no title line, no preamble, no code fence.
