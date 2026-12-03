# SaaS role+action prompt store (vendored)

`roles/<role>/<action>.md` and `roles/<role>/_system.md` are byte-for-byte copies of
`apps/tamma-elsa/src/Tamma.Api/Prompts/` in Tam-ma/tamma, at the commit pinned in
`saas-prompts.lock`. `saas-prompts.sha256` lists each file's hash. Front matter
(`variables`, `enableTools`, `maxTokens`, `version`) is kept as is.

`tamma-threads` embeds these files at build time (`build.rs`) as the built-in layer's
`prompts` entries `roles/<role>/<action>`. Nothing is fetched at runtime.

Don't edit these files by hand. To move the pin, run one command:

```sh
python3 scripts/sync-saas-prompts.py sync <tamma-commit-sha>
```

It copies the files, refuses secret-like or machine-specific content, and rewrites the
lock and the manifest. No code changes are needed. CI (`SaaS Prompt Store Pin`) runs
`sync-saas-prompts.py check --upstream` and fails when the files differ from the pinned
commit or from the manifest.

People change prompts without touching these files:

- **Your edit:** Settings → Agents → Prompts writes `~/.tamma/templates/prompts/roles/<role>/<action>.md`.
- **Project:** commit `<repo>/.tamma/templates/prompts/roles/<role>/<action>.md`.

A prompt resolves in this order: the project's file, then your edit, then the built-in
action, then the role's `_system` prompt. If none of these exists, the step fails with
`PROMPT.NOT_FOUND`.
