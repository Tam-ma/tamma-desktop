# Fast Decisions (TypeSafe Jev)

Fast decisions is an **optional, experimental** feature that lets Tamma use [TypeSafe Jev](https://docs.typesafe.ai/) for quick yes/no, multiple-choice, and complexity judgments instead of spending full coding-model turns on routine routing and triage checks.

- **Off by default.** Tamma Desktop works completely without it and never requires a TypeSafe account.
- **No code generation or tool execution.** TypeSafe Jev only answers structured questions with probabilities. Writing code, planning, running tools, and enforcing permissions stay on your local tools and Tamma's deterministic safety rules.
- **Always has a fallback.** If TypeSafe is unreachable, times out (default 1.5 s), returns an error, or is below the calibrated confidence threshold, Tamma falls back to its standard local rules or existing coding-tool flow.

## Where to find it

Open **Settings → Agents → Fast decisions (TypeSafe Jev)** (marked **Experimental**). No launch flag is required; legacy `--experimental=jev` and `TAMMA_EXPERIMENTAL=jev` launch options are still accepted harmlessly as a no-op.

## Consent and API key

Fast decisions is off by default, and **nothing is sent to TypeSafe** during work or chat until all three of the following are true:

1. **You explicitly accept consent** in **Setup & consent**. Before first use, Tamma displays:

   > Fast decisions sends TypeSafe only action types, your automation level and abstract counts and categories. Never code, commands, file paths, issue text or your messages.

2. **You enter your own TypeSafe API key.** (Use **Get a key** to open `https://console.typesafe.ai/settings/keys` in your browser.)
3. **You turn on at least one decision point** under **Decision points**.

### How your API key is stored

- Your key is stored **only in your operating system's credential store** (macOS Keychain, Windows Credential Manager, or Linux system keyring).
- It is **never written** to configuration files, SQLite databases, logs, or decision events.
- Tamma **never displays the saved key back** in the UI — only whether a key is saved and its last 4 characters. The input field is masked and cleared as soon as saving succeeds or you leave the page.
- **Check key** runs a free read-only `GET /v1/models` request (never a paid decision call) and reports whether TypeSafe accepted or rejected the saved key.
- **Replace key** updates the saved key; **Remove key** asks for confirmation and then deletes the entry from your credential store.

## Exactly what is sent to TypeSafe

Every request uses the pinned model **`jev-1.14.0`** over HTTPS to `https://api.typesafe.ai/v1/systemone` and carries **only a strictly typed abstract state** made of closed enums, booleans, and counts — never free-text strings:

| Point | Abstract fields sent |
|---|---|
| Model size per task (P3) | `role` category, coarse `task_size` bucket, `line_count_bucket` |
| Tool safety hints (P4) | `tool_kind` (all MCP tools collapse to `external_tool`), `operation` category, local `baseline` disposition, `autonomy_level` |
| Review feedback (P5) | `verdict`, `reviewer_kind` (`agent` / `human`), issue severity & category tags, counts, `file_kinds_touched` (`src` / `test` / `config` / `ci` / `docs` / `other`) |
| Failure recovery (P6) | `failure_class` (`compile` / `test` / `lint` / `timeout` / `tool_error` / `network` / `other`), `attempt_count`, `stage` category, `touched_file_kinds`, `duration` bucket, `retryable`, `outcome_unknown` |
| Notifications (P7) | `event_class` (`finished` / `failure` / `approval`) |

### What is never sent

- **Chat intent (P1) and clarity checks (P2) are permanently local** — your messages, issue descriptions, and findings are never sent to TypeSafe.
- **Code files, commands, command arguments, and file paths** are never sent.
- **Review comment text, issue IDs, failure logs, stack traces, and error messages** are never sent.
- **MCP server/tool names, environment variables, credentials, and API keys** are never sent.

## Decision points and modes

You control each of the five active decision points independently in **Settings → Agents → Fast decisions (TypeSafe Jev) → Decision points**:

| Point | Plain-English label | What it evaluates |
|---|---|---|
| P3 | Model size per task | Role category and coarse size buckets to choose between your configured smaller and larger models per role |
| P4 | Tool safety hints | Risk hints on abstract tool action categories (run / ask / refuse) |
| P5 | Review feedback | Abstract severity/category tags, counts, and touched file kinds |
| P6 | Failure recovery | Abstract failure class, attempt count, stage, touched file kinds, and duration bucket |
| P7 | Notifications | Abstract event class (`finished`, `failure`, `approval`) |

Each point can be set to:

- **Off:** No requests are sent to TypeSafe for this point.
- **Compare only** (`observe`): Evaluates in the background and logs the result alongside Tamma's normal behaviour without changing anything or showing hints.
- **Show suggestions** (`recommend`): Shows suggestions/explanations while keeping Tamma's standard choice.
- **Use when confident** (`act`): Applies the decision only when TypeSafe's confidence meets the point's calibrated threshold. This option stays disabled until calibrated thresholds exist for the point, and turning a point on always starts in **Compare only**.

### Non-negotiable safety rule for Tool safety hints (P4)

TypeSafe Jev can **only tighten permissions** on its own (for example, escalating a routine call to ask for your approval). It can **never** loosen or bypass Tamma's deterministic safety rules: if local policy says to ask or refuse, that policy always wins, and the **Recent decisions** list records that the safety rule was kept.

## Usage, cost, and explanations

- TypeSafe Jev usage ($0.042 per million input tokens; output tokens are free) appears as its own `TypeSafe/Jev` line in **Usage & Limits**.
- Every evaluated decision is recorded locally and shown in plain English under **Recent decisions** (for example: *"Tamma judged this a small change (92%), so it used Claude Haiku."*), including whether it was applied, shown as a suggestion, compared in the background, overridden, or fell back to standard rules.

## Privacy and TypeSafe data handling

Before enabling fast decisions, note how TypeSafe handles API data (as documented by TypeSafe):

- TypeSafe states that **customer API data is not used to train models**.
- TypeSafe publishes a Data Processing Addendum (DPA) with a **72-hour breach notice** and **EU Standard Contractual Clauses (SCCs)**.
- **Retention uncertainty:** TypeSafe does **not** publish a standard retention period for API requests, and zero data retention is offered only on enterprise plans.
- **Region uncertainty:** TypeSafe does **not** document a regional processing or data-residency choice.

If your organisation requires guaranteed zero retention or a specific processing region, keep fast decisions turned off unless you have an enterprise agreement with TypeSafe covering those terms.

## How to disable or remove everything

You can stop using fast decisions at any time:

- **Pause one point:** Switch that point to **Off** in **Decision points**.
- **Stop all requests immediately:** Select **Revoke consent** in **Setup & consent**. This stops every TypeSafe request immediately — including **Compare only** — even if your key is still saved in the keychain.
- **Delete your saved key:** Select **Remove key** (and confirm) in **Setup & consent** to delete the credential from your OS credential store.
