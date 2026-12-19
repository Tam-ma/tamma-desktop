---
schema: 1
kind: pr
pr: 881
title: Close aliased-read and Python gaps in check pins without over-pinning
date: 2026-12-18
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

Follow-up to #879, stacked on it while its CI ran. It treats fs, child_process,
vm, module and worker_threads imports and aliased read bindings as unresolved,
pins literal paths passed to read calls, and traces local Python imports and
python invocations. The auxiliary pins from #879 (ignore files, snapshots,
example env files, mocks and fixtures) now apply only to unresolved scripts and
test runners, and case-collision checks look only at paths touched in the new
commit. Four further review rounds each found more ways a check script can
reach a file indirectly.

## What we learned

Pinning too much is also a defect: a loose basename match on setup or mock
files over-pinned ordinary app components, so only test-named files count. The
rounds kept finding the same class of gap: URL and path.join reads, workspace
package imports, tsconfig path aliases, shell control-flow keywords and wrapper
prefixes, Makefile and justfile recipes, tool configs that import local files,
and compilers or binaries built by another Makefile target. When a check script
cannot be fully traced, fail closed to a broad non-src pin while ordinary src
edits still carry forward. The whole change lives in one very large file, so each
round needs a probe test per finding, not a spot check.
