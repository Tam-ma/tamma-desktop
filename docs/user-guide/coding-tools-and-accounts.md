# Coding tools and accounts

Tamma runs coding tools on your computer and uses your own subscriptions. Local work does not require a Tamma account.

## Check a tool

Open **Settings → Providers → Accounts**. Tamma can check locally installed tools such as Claude Code, Codex, Gemini CLI, Cursor Agent, and OpenCode.

For each tool, you can see whether it is installed, whether sign-in is needed, and whether it is ready to use. Use **Check setup** or **Refresh** to update the status.

## Codex with its own settings

Codex can keep its own saved rules, approved hooks and similar settings. For now, Tamma does not start Codex when it finds one, or when it can't read a Codex settings file.

The work goes to the next model for the role, and the chat says which file it was and which model continues. With no other model, Tamma says which file it is: remove the entry, or use another tool. Codex plugins are off in Tamma's turns.

Tamma starts Codex versions 0.161 to 0.180. With an older one, update Codex to 0.180. With a newer one, the work goes to the next model until a Tamma update supports it.

A full fix is coming: Codex will then run in Tamma without these entries, and you can keep them.

## Files Codex's commands can't read

Commands that Codex runs in Tamma can't read your keys and sign-in files, your browser's and other tools' data, Tamma's own data, or the `.env` files Tamma finds in this project, in the folders above it and in your home folder. This also holds for a command you allowed. If a command needs a value from such a file, run it yourself.

- Tamma looks for `.env` files before each message. One that is made while Codex works is closed from the next message on. In this project, `.env.example`, `.env.sample` and `.env.template` stay readable.
- `.env` files of a project somewhere else, for example on another drive, are not closed.
- Outside the project, on Linux and Windows, Tamma searches up to three folders deep (and stops after 100,000 entries) when looking for other projects' `.env` files.
- Your Git settings are closed too, because they can hold passwords. Codex's commands get your name, your email and what a commit needs, but no passwords and no aliases.
- If you sign your commits, Codex can't make one: the commit stops with a message, and you can make it yourself.
- `~/.npmrc` stays closed so steps can't read your private registry tokens. If an `npm`, `pnpm` or `yarn` command fails to install a private package, install the packages yourself in the project folder, then continue.
- With too many private files to close, Tamma does not start Codex and says so.
- This applies on macOS, on Linux, and on Windows with Codex's elevated sandbox (administrator setup).

## Sign in

Use the tool's official sign-in flow. Some tools open a sign-in page and show a code to confirm.

Tamma never sees your password or token. Credentials stay with the coding tool. If sign-in fails, finish signing in through that tool and check the setup again.

## Choose models for work

**Settings → Providers → Models for each task** controls the model order for different kinds of work. **Rules for each role** limits which tools or models a role may use.

**When one runs out** controls what Tamma uses next when an account reaches its limit, and when it returns to the preferred account.

## Claude Code in Tamma

Every tool call Claude Code makes in Tamma goes through your approval level. Your own Claude Code deny rules still apply too.

- Tamma needs Claude Code 2.1.273 or newer. With an older version, the next account in your list takes the turn, and **Settings → Providers** says to update.
- Your Claude Code hooks don't run in Tamma. Tamma says so once for each account that has some.
- A file you name with `@` in a message isn't attached. The agent reads it itself, and Tamma asks you first when it is outside the project.
- A `CLAUDE.md` or an import that leads out of the project or to a secret file is left out, and the thread names it.
- Starting a skill always needs your approval in chat, and workflow steps run without skills.
- A skill that runs commands while it loads doesn't load in Tamma. The agent can still read the skill's file and ask to run its commands.
- A message that starts with `/` is read as text: it doesn't run a Claude Code command. Ask for a skill by name instead.
- Tamma checks Claude Code before each turn. If it doesn't answer within a minute, the next account in your list takes the turn. Update Claude Code, and rebuild the SDK bridge if the account uses it.
- If Claude Code uses a tool without asking Tamma, Tamma stops the turn and gives the account no more work until it is checked again.
- If your organization manages Claude Code with hooks or its own list of allowed permissions, Tamma can't use it, and the next account takes the turn.

## Switch an account during work

Ask Tamma in project chat to switch the account for the current workflow stage, a sub-agent in the project, or the chat itself. You can name an account and model, or ask Tamma to pick the next available account from the role’s fallback list. Tamma can use an account outside that list only after every ranked option is unavailable and the project’s approval rules allow it.

A switch takes effect on the next safe turn. Work waiting on account limits can resume on the selected account. Tamma can give the next agent a redacted summary, recent chat, or accepted workflow documents. The agent reads that material as reference and checks the workspace before taking action when earlier tools may have changed it.

## Ask Tamma about models and limits

Ask Tamma which models an account offers. The `providers.models` tool (`tamma_providers_models` for agents using MCP) refreshes model lists by default. Use `account_id` or `provider` to narrow the results, or `refresh: false` to use the saved catalog. If discovery fails for an account, Tamma reports why and shows the fallback models it has.

Ask Tamma how much usage is left or when an account resets. `providers.limits` covers API accounts, CLI tools, and ACP agents such as Antigravity, Kimi Code, and GLM. It includes enabled accounts you haven't ranked yet and marks accounts that are already in a fallback list. A reset time can be exact, estimated, or unknown.

## Coming in v0.1.10

- Account folders and more than one account per coding tool.
- Per-account model choices and automatic model discovery.
- Automatic limit checks.
- ACP agents, including Kimi Code, GLM, Qwen, and Goose.
