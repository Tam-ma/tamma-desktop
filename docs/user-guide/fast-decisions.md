# Fast decisions

Fast decisions is an optional, experimental feature. It uses TypeSafe Jev for small structured choices — such as what a chat message asks for, whether an issue is clear enough to plan, which configured model size fits a task, tool safety hints, review triage, failure recovery, and notification priority.

It does not write code or run tools. Tamma and your coding tools keep control of the work and its permissions. Chat intent and clarity checks are asked only in **full** context: in privacy mode (**abstract**) they stay local on your own tools and nothing is sent.

## What is sent

By default (**full** context), fast decisions sends TypeSafe the real code and text each decision needs, such as parts of files, commands, issue and review text, and log lines, under **TypeSafe's published data terms**:

- Known keys and tokens are removed before anything is sent.
- Secret files (such as `.env`, SSH and cloud keys) are never sent.
- Tamma keeps no question, context or option text in its own records: only ids, probabilities, tokens and cost.

**Privacy mode (opt-in):** turn on **Send only abstract categories (privacy mode)** to send only action types, counts and categories instead. Decisions may be less accurate. The setting lives only in Tamma's own settings, never in a project's files.

## Turn it on

Fast decisions is off by default and needs no launch flag. Open **Settings → Agents → Fast decisions (TypeSafe Jev)** (marked **Experimental**):

1. Read and accept the consent notice:
   > Fast decisions sends TypeSafe the real code and text each decision you turn on needs, such as parts of files, commands, issue and review text, and log lines, under TypeSafe's published data terms. Known keys and tokens are removed first, and secret files such as .env or SSH keys are never sent.

   If you accepted an earlier version of this notice, accept the new text again: nothing is sent until you do.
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
