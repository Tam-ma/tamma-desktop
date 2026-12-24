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

People change prompts without touching these files. Role prompts are agent instructions,
so only layers Tamma owns can change them:

- **Your edit:** Settings → Automation → Prompts with no project picked writes
  `~/.tamma/templates/prompts/roles/<role>/<action>.md`.
- **One project:** the same page with a project picked saves the edit in Tamma's own
  per-project settings (a runtime row keyed by the project, like other Desktop-only
  project settings). Nothing is written to the repository.

A prompt resolves in this order: the project's edit, then your edit, then the built-in
action, then the role's `_system` prompt. While the store may still bring a prompt the stage
needs and no layer has it (no index has come yet, or the index lists it and its file is still
downloading), the stage waits for it: `PROMPT.DOWNLOADING`, with the store keys it waits for.
The run keeps its status, the chat says why in one line, and the run goes on by itself when
the prompts come; there is no limit to the wait, and it never runs on another prompt
(`tamma_workflows::prompt_wait`). When the store's index lists the action but this app refused
its entry, the `_system` fallback runs the step, and it is never quiet: the daemon logs it once
per action and reason, and Settings shows the action as using the general prompt, with the
reason. If none of these exists, the step fails with `PROMPT.NOT_FOUND`, whose message says
why: this app refused the signed index's entry for this action or its role's `_system` (each
refusal is in the log with its reason), or the store has no such prompt. If the prompt that
answered does not render, the step fails with `PROMPT.TEMPLATE_INVALID`. An edit that would
not render is refused when it is saved.

Files a repository commits are never read for role prompts: neither
`<repo>/.tamma/templates/prompts/roles/...` nor a `prompts` entry in `<repo>/.tamma/local.toml`.
The older per-role overrides (`~/.tamma/templates/prompts/roles/<role>.md`) are not used by
workflow stages either, and nothing migrates them.
