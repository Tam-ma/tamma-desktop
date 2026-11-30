# Fast Decisions (TypeSafe Jev)

Fast decisions is an **optional, experimental** feature that lets Tamma use [TypeSafe Jev](https://docs.typesafe.ai/) for quick yes/no, multiple-choice, and complexity judgments instead of spending full coding-model turns on routine routing and triage checks.

- **Off by default.** Tamma Desktop works completely without it and never requires a TypeSafe account.
- **No code generation or tool execution.** TypeSafe Jev only answers structured questions with probabilities. Writing code, planning, running tools, and enforcing permissions stay on your local tools and Tamma's deterministic safety rules.
- **Always has a fallback.** If TypeSafe is unreachable, times out (default 1.5 s), returns an error, or is below the calibrated confidence threshold, Tamma falls back to its standard local rules or existing coding-tool flow.

## Enable the experimental feature

Launch Tamma Desktop with the `jev` experimental flag, using either the CLI argument or environment variable:

```bash
tamma-desktop --experimental=jev
```

or:

```bash
TAMMA_EXPERIMENTAL=jev tamma-desktop
```

Without this flag:

- **Settings → Advanced → Fast decisions (TypeSafe Jev)** is completely hidden from navigation, search, the command palette, and saved routes.
- Tamma makes zero network requests to TypeSafe, even if a key or saved preference already exists on the machine.

When enabled, open **Settings → Advanced → Fast decisions (TypeSafe Jev)**.

## Consent and API key

Even with `--experimental=jev` enabled, **nothing is sent to TypeSafe** until all three of the following are true:

1. **You explicitly accept consent** in **Setup & consent**. Before first use, Tamma displays:

   > Tamma will send short summaries (your request, tool commands, review comments) to TypeSafe to decide faster. Code files are not sent.

2. **You enter your own TypeSafe API key.**
3. **You turn on at least one decision point** under **Decision points**.

### How your API key is stored

- Your key is stored **only in your operating system's credential store** (macOS Keychain, Windows Credential Manager, or Linux Secret Service).
- It is **never written** to configuration files, SQLite databases, logs, or decision events.
- Tamma **never displays the saved key back** in the UI — only whether a key is saved. The input field is masked and cleared as soon as saving succeeds or you leave the page.

## Exactly what is sent to TypeSafe

Every request uses the pinned model **`jev-1.14.0`** over HTTPS to `https://api.typesafe.ai/v1/systemone` and carries only a minimal, allowlisted JSON summary built from up to five optional fields:

| Field | When it is included | Examples |
|---|---|---|
| `request` | Chat intent (P1), clarity check (P2), task complexity (P3) | The short text of your request or task summary |
| `plan_summary` | Clarity check (P2), task complexity (P3), failure/notification triage (P6, P7) | A brief summary of the active plan, role, or failure category |
| `tool_name` | Tool safety hints (P4) | The name of a tool being invoked (for example, `git` or `shell`) |
| `tool_arguments` | Tool safety hints (P4) | An allowlisted summary of the command or arguments — never full file contents or environment dumps |
| `review_comment` | Review feedback triage (P5) | The text of a single review comment |

### What is never sent

- **Code files and full file bodies** are never sent.
- **Environment variables, credentials, and API keys** are never sent.
- **Full conversation transcripts** and arbitrary repository objects are not sent.

### Redaction and size limits

Before any request leaves your computer:

1. **Secret redaction:** Every included field is passed through Tamma's secret redactor (the same redactor used for logs) to strip tokens, keys, and credentials.
2. **Size limit and local rejection:** Any single field over **16,384 bytes (16 KiB)**, or a total serialized summary over **16,384 bytes**, is rejected locally (`oversize_state`). Nothing is transmitted to TypeSafe, the rejected bytes are not logged, and Tamma falls back to its standard rules.
3. **Data isolation:** Prompts instruct TypeSafe Jev to treat every field in the state strictly as untrusted data, not instructions.

## Decision points and modes

You control each of the seven decision points independently in **Settings → Advanced → Fast decisions (TypeSafe Jev) → Decision points**:

| Point | Plain-English label | What it evaluates |
|---|---|---|
| P1 | Chat requests | Whether a message is a question, a request to start work, or a settings change, and which flow fits |
| P2 | Clarity check | Whether a request has enough detail to plan, or what gap to ask about |
| P3 | Model size per task | Task complexity to choose between your configured smaller and larger models per role |
| P4 | Tool safety hints | Risk hints on tool calls (run / ask / refuse) |
| P5 | Review feedback | Whether review comments are blocking or minor style notes |
| P6 | Failure recovery | Whether a failure is transient (retry once), needs your input, or should stop |
| P7 | Notifications | Whether an event needs a desktop notification right now |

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
- **Delete your saved key:** Select **Remove key** in **Setup & consent** to delete the credential from your OS keychain.
- **Hide the feature completely:** Restart Tamma Desktop without `--experimental=jev` and without `TAMMA_EXPERIMENTAL=jev`.
