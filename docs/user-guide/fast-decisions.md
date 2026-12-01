# Fast decisions

Fast decisions is an optional, experimental feature. It uses TypeSafe Jev for small structured choices — such as which configured model size fits a task, tool safety hints, review triage, failure recovery, and notification priority — using **only abstract metadata**.

It does not write code or run tools. Tamma and your coding tools keep control of the work and its permissions. Chat intent/flow selection and clarity checks stay permanently local on your own tools and are never sent to TypeSafe.

## What is sent (abstract data only)

Fast decisions sends TypeSafe only action types, your automation level, and abstract counts and categories (closed enums, booleans, and counts):

- **Model size per task (P3):** role category and coarse size buckets.
- **Tool safety hints (P4):** tool category (MCP tools collapse to `external_tool`), abstract operation category, local policy baseline, and your automation level.
- **Review feedback (P5):** verdict, reviewer kind (`agent` vs `human`), severity/category tags, issue counts, and touched file kinds (`src`, `test`, `config`, `ci`, `docs`, `other`).
- **Failure recovery (P6):** failure class (`compile`, `test`, `lint`, `timeout`, `tool_error`, `network`, `other`), attempt count, stage category, touched file kinds, duration bucket, and retry flags.
- **Notifications (P7):** event class (`finished`, `failure`, `approval`).

**Never sent:** code, commands, command arguments, file paths, MCP server/tool names, issue text, review comments, failure logs, or your messages.

## Turn it on

Fast decisions is off by default and needs no launch flag. Open **Settings → Agents → Fast decisions (TypeSafe Jev)** (marked **Experimental**):

1. Read and accept the consent notice:
   > Fast decisions sends TypeSafe only action types, your automation level and abstract counts and categories. Never code, commands, file paths, issue text or your messages.
2. Add your own TypeSafe API key (use **Get a key** to open TypeSafe Console, then paste your key and click **Save key**).
3. Optionally click **Check key** to verify your key with a free read-only check (`GET /v1/models`) before turning anything on.
4. Turn on the decision points you want.

Your key is stored only in your operating system's credential store (macOS Keychain, Windows Credential Manager, or Linux system keyring). After saving, Tamma shows only the last 4 characters and offers **Check key**, **Replace key**, and **Remove key**. With consent off or no key saved, Tamma makes zero requests to TypeSafe. Legacy `--experimental=jev` launch flags are still accepted harmlessly as a no-op.

## Modes and safety

Each decision point starts in **Compare only**. **Show suggestions** keeps the standard choice while showing the suggestion. **Use when confident** applies a choice only when a calibrated threshold allows it.

Tool safety hints can only make Tamma ask more often. They cannot approve a command that the normal rules would ask about or refuse.

**Recent decisions** explains what happened in plain English, including suggestions, comparisons, fallbacks, and cases where the normal safety rule won.

## Turn it off

- Turn off individual decision points at any time.
- **Revoke consent** stops all TypeSafe requests immediately, even if a key is still saved.
- **Remove key** (after confirmation) deletes the saved key from your credential store.

Read the [full fast decisions guide](../guides/FAST-DECISIONS.md) for TypeSafe data-handling notes and details on each point. For the technical background and current evidence limits, see the [Jev study](../research/JEV-STUDY.md).
