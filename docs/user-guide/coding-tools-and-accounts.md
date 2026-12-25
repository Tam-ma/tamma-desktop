# Coding tools and accounts

Tamma runs coding tools on your computer and uses your own subscriptions. Local work does not require a Tamma account.

## Check a tool

Open **Settings → Providers → Accounts**. Tamma can check locally installed tools such as Claude Code, Codex, Gemini CLI, Cursor Agent, and OpenCode.

For each tool, you can see whether it is installed, whether sign-in is needed, and whether it is ready to use. Use **Check setup** or **Refresh** to update the status.

## Codex with its own rules, hooks or approvals

In Tamma, calls are approved by Tamma. For now it does not start Codex when one of these is in your Codex folder (`~/.codex`), in the project's `.codex` folder or in this computer's Codex settings:

- a rule that allows commands. Codex saves one itself when you choose not to be asked again: look in `~/.codex/rules/default.rules`;
- a hook you approved in Codex. A hook you never approved is fine with Codex 0.129 or later, which skips it;
- a setting that approves tools by itself;
- in the project's settings, anything that starts a program.

The work goes to the next model for the role, and the chat says which file it was and which model continues. With no other model, Tamma says which file it is: remove the entry, or use another tool. Rules that only forbid or ask are fine. Codex plugins are off in Tamma's turns.

A full fix is coming: Codex will then run in Tamma without these entries, and you can keep them.

## Sign in

Use the tool's official sign-in flow. Some tools open a sign-in page and show a code to confirm.

Tamma never sees your password or token. Credentials stay with the coding tool. If sign-in fails, finish signing in through that tool and check the setup again.

## Choose models for work

**Settings → Providers → Models for each task** controls the model order for different kinds of work. **Rules for each role** limits which tools or models a role may use.

**When one runs out** controls what Tamma uses next when an account reaches its limit, and when it returns to the preferred account.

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
