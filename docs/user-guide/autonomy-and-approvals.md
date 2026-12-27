# Autonomy and approvals

The autonomy dial runs from **0 to 100** (default **75**) and controls what Tamma may do without asking first. Higher numbers mean fewer questions.

These are the default thresholds. Your custom rules can require approval at a higher level. They cannot remove the approvals listed under [What always asks](#what-always-asks).

## What still asks at each level

### 0

At 0, Tamma asks before every action it controls. A coding tool can also run commands by its own rules, inside its own sandbox.

### 40 and 65

At autonomy 40, Tamma can switch to an eligible account and model from the role’s fallback list. At autonomy 65, Tamma can also switch outside the list after every ranked option is unavailable. Below each threshold, Tamma asks you to approve the switch. The default of 75 covers both switches, subject to your custom rules.

### 75

Tamma can read project files, research, plan, review diffs, edit its own working copy, and run declared tests. It still asks to:

- Accept plans, reviews, and design documents with higher thresholds.
- Push a branch or update an issue.
- Run an arbitrary command or open a pull request.
- Send a message outside the computer or across project boundaries.
- Merge a pull request.

Automatic edits are limited to the working copy created for the run. Other writes can still ask.

### 94

Tamma still asks to merge a pull request. The actions under [What always asks](#what-always-asks) also ask.

### 95–100

Tamma can merge a pull request without asking. Merging into your local starting branch (`git.merge.base`, level 100, minimum 100) only applies in a local-only repository with no remote, never after a refusal or an opened pull request, and always asks below 100. The actions under [What always asks](#what-always-asks) still ask.

## Platform and tool limits

- **Coding tools that can ask:** Claude Code and Codex ask Tamma before commands and edits. Other tools (such as OpenCode, Pi, Cursor, and Gemini CLI) cannot ask Tamma before acting and are not sandboxed by Tamma yet; Tamma refuses to run them for read-only requirements or pre-merge checks.
- **Windows project checks:** On Windows, project checks are not yet sandboxed to the working copy, so Tamma asks you on your computer before running each check command.
- **Dependency installs:** Tamma scrubs registry tokens from the environment, and locks installs to the working copy where supported. If a token file (such as `.npmrc`) sits inside the project folder itself, install scripts can read it because it is part of the working copy.

## Commands that can run without asking

At autonomy 75 and above, safe read-only commands can run when their paths stay inside the working copy. Supported readers include `cat`, `ls`, `head`, `tail`, `find`, `grep`, `rg`, and read-only forms of `git status`, `git diff`, `git log`, and `git show`.

Every stage of a pipeline or command list must pass the same checks. Safe pipeline filters include `wc`, `sort`, `uniq`, `cut`, `tr`, simple `sed`, `awk`, and `jq` forms.

Examples:

```sh
cat README.md | head -50
grep -r TODO src | wc -l
cd src && ls
git log --oneline | head
```

A write, path escape, command substitution, unsafe stage, or request for extra permissions makes the command ask. Declared test commands can also run at 75.

## What always asks

These actions need a person at every dial setting:

- Force-pushing.
- Deleting a repository or branch.
- Deploying to production.
- Revealing or rotating a secret.
- Calling a dynamic external tool.

An approval card waits until you answer it, cancel the turn or quit Tamma; a call you did not answer never runs. Fast decisions, when enabled, can make a command ask; they cannot make an unsafe command run automatically.
