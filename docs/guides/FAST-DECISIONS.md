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

   > Fast decisions sends TypeSafe the real code and text each decision you turn on needs, such as parts of files, commands, issue and review text, and log lines, under TypeSafe's published data terms. Known keys and tokens are removed first, and secret files such as .env or SSH keys are never sent.

2. **You enter your own TypeSafe API key.** (Use **Get a key** to open `https://console.typesafe.ai/settings/keys` in your browser.)
3. **You turn on at least one decision point** under **Decision points**.

There is one consent for Fast decisions. It covers real code and text; there is no separate consent for each kind of context.

### Consent version

Tamma records which version of the consent text you accepted (`decisions.consent_version`, set by Tamma when you accept; it cannot be set by hand through Tamma). The current version is **2**. A consent given under an older text, including every consent given before version 2, **no longer counts**: nothing is sent to TypeSafe until you read the new text and accept it again. Settings shows a notice when this is needed.

### How your API key is stored

- Your key is stored **only in your operating system's credential store** (macOS Keychain, Windows Credential Manager, or Linux system keyring).
- It is **never written** to configuration files, SQLite databases, logs, or decision events.
- Tamma **never displays the saved key back** in the UI — only whether a key is saved and its last 4 characters. The input field is masked and cleared as soon as saving succeeds or you leave the page.
- **Check key** runs a free read-only `GET /v1/models` request (never a paid decision call) and reports whether TypeSafe accepted or rejected the saved key.
- **Replace key** updates the saved key; **Remove key** asks for confirmation and then deletes the entry from your credential store.

## What is sent to TypeSafe

Every request uses the pinned model **`jev-1.14.0`** over HTTPS to `https://api.typesafe.ai/v1/systemone`.

### Context mode

`decisions.context_mode` decides how much context each request carries:

- **`full` (the default).** Each decision sends the real context it needs: code, commands, issue, review and log text. Known credential shapes (provider keys, forge tokens, JWTs, PEM private keys) are replaced with `[REDACTED]` before anything leaves your computer. Text that names a secret file or carries a credential value is never sent: a decision point leaves that piece out, and a `jev.decide` request carrying it is refused. Content from secret paths (what the `fs.read.secrets` rule covers: `.env` files, `~/.ssh`, `~/.aws`, key files and similar) is never sent.
- **`abstract` (opt-in privacy mode).** Requests carry only abstract wording, closed categories and counts. Turn it on with **Send only abstract categories (privacy mode)** in **Setup & consent**. Decisions may be less accurate.

`decisions.context_mode` is read **only** from Tamma's own runtime settings (what Settings writes), never from a repository's `.tamma/` files or any other file a project could commit.

Every decision sends its typed state. In `full` mode it also sends its own real context, as **untrusted data** in a separate `untrusted` field of the request, never inside the question Jev is asked:

| Point | Typed state (both modes) | Real context (`full` mode only) |
|---|---|---|
| Chat intent (P1) | `message_size` and `line_count_bucket` buckets | your chat message |
| Clarity check (P2) | `brief_size` and `line_count_bucket` buckets, `has_findings` | the issue brief |
| Model size per task (P3) | `role` category, coarse `task_size` bucket, `line_count_bucket` | the task text |
| Tool safety hints (P4) | `tool_kind` (all MCP tools collapse to `external_tool`), `operation` category, local `baseline` disposition, `autonomy_level` | the tool name, and its command or arguments |
| Review feedback (P5) | `verdict`, `reviewer_kind` (`agent` / `human`), issue severity & category tags, counts, `file_kinds_touched` (`src` / `test` / `config` / `ci` / `docs` / `other`) | the review summary, each issue's text, and the earlier blockers |
| Failure recovery (P6) | `failure_class` (`compile` / `test` / `lint` / `timeout` / `tool_error` / `network` / `other`), `attempt_count`, `stage` category, `touched_file_kinds`, `duration` bucket, `retryable`, `outcome_unknown` | the failure (code and message) and the end of its log |
| Notifications (P7) | `event_class` (`finished` / `failure` / `approval`) | a short summary of the event |

Each piece of real context is kept short (every field has its own size cap), and:

- known credential shapes are replaced with `[REDACTED]` first;
- a piece that names or quotes a secret file, or carries a credential value, is left out whole;
- outside text (chat message, issue, review, comment and log text) can never unlock anything. The options Jev chooses from are written by Tamma, Tool safety hints still only tighten, and hard caps and the matrix floor always apply.

In `abstract` mode, and in a benchmark run started with `"context_mode": "abstract"`, no real context is sent. P1 and P2 are asked only with their text, so in `abstract` mode they make no request and stay local.

### Jev as a reasoning step (`jev.decide`)

When a project turns on `project.jev_reasoning`, the orchestrator may ask Jev a question with optional context and options. In `full` mode the question, context and options are real text, redacted as above, and the context travels in the same `untrusted` field as the decision points' real context; in `abstract` mode a request that names a path, file, link, issue or person, or carries anything shaped like a credential, is refused and never sent.

You turn it on per project in **Settings → Projects → Jev reasoning**, or without Desktop with `tamma unattended jev-reasoning --project <id> on|off` while an unattended folder's setup is open. It is stored only in Tamma's own runtime settings, never read from a file in the repository, and an agent can never change it. It is enough on its own: every chat with that project's Tamma gets the `jev.decide` tool. It never replaces consent: Jev answers only after you accept Fast decisions consent and save a key. Changing it records `PROJECT.JEV_REASONING.CHANGED` with the project id and the new value only.

### What is never sent or stored

- **Chat intent (P1) and clarity checks (P2) send nothing in `abstract` mode.** They are asked only in `full` mode, with their text as untrusted data.
- **Secrets:** API keys, tokens, credentials and the content of secret files are never sent.
- **Your TypeSafe key** is never written to configuration, logs or decision events.
- **No question, context or option text is written to Tamma's events or records.** Records keep ids, probabilities, tokens and cost only.

## Decision points and modes

You control each of the seven decision points independently in **Settings → Agents → Fast decisions (TypeSafe Jev) → Decision points**:

| Point | Plain-English label | What it evaluates |
|---|---|---|
| P1 | Chat intent | In `full` mode only: whether your chat message asks a question, asks for work, or asks for a settings change. Acting, it adds one line, written by Tamma, to the chat's instructions; starting work still needs your approval |
| P2 | Clarity check | In `full` mode only: whether an issue is clear enough to plan, needs one question to its author, or needs a person's decision. Acting, it writes the ambiguity assessment in place of the analyst's turn |
| P3 | Model size per task | Role category and coarse size buckets (and, in `full` mode, the task text) to choose between your configured smaller and larger models per role |
| P4 | Tool safety hints | Risk hints on tool action categories (run / ask / refuse) (and, in `full` mode, the tool and its command) |
| P5 | Review feedback | Severity/category tags, counts, and touched file kinds (and, in `full` mode, the review text) |
| P6 | Failure recovery | Failure class, attempt count, stage, touched file kinds, and duration bucket (and, in `full` mode, the failure and its log) |
| P7 | Notifications | Event class (`finished`, `failure`, `approval`) (and, in `full` mode, a short summary) |

Each point can be set to:

- **Off:** No requests are sent to TypeSafe for this point.
- **Compare only** (`observe`): Evaluates in the background and logs the result alongside Tamma's normal behaviour without changing anything or showing hints.
- **Show suggestions** (`recommend`): Shows suggestions/explanations while keeping Tamma's standard choice.
- **Use when confident** (`act`): Applies the decision only when TypeSafe's confidence meets the point's calibrated threshold. This option stays disabled until calibrated thresholds exist for the point, and turning a point on always starts in **Compare only**.

### Non-negotiable safety rule for Tool safety hints (P4)

TypeSafe Jev can **only tighten permissions** on its own (for example, escalating a routine call to ask for your approval). It can **never** loosen or bypass Tamma's deterministic safety rules: if local policy says to ask or refuse, that policy always wins, and the **Recent decisions** list records that the safety rule was kept.

A call Tamma's rules allow (a known action under your autonomy level) is never sent to Tool safety hints: it runs at once, so nothing delays it (owner's rule, 2026-12-06), and no model is asked (the supervisor's ruling on #578, which removed the model from this path; see [AGENT-ASKS.md](../spec/AGENT-ASKS.md#no-delay-under-the-threshold)). Tool safety hints review only the calls the rules do not allow outright.

## Benchmark mode (benchmark data folders only)

In a benchmark data folder (one marked with `tamma unattended init`; decided once when the daemon starts, never in a normal folder or one Tamma Desktop has opened), a run can start with its own Jev settings through the `orc.chat` `jev` parameter, next to its `run_id`:

```json
{"project_id": "shop", "text": "…", "run_id": "bench-4-run-1",
 "jev": {"context_mode": "full", "thresholds": {"P3": {"small": 0.8, "large": 0.8}, "P4": {"ask": 0.7}, "jev": {"answer": 0.75}}}}
```

- Every point (P1–P7 and `jev.decide`) then runs in **act mode** with the run's thresholds. A point without a threshold does not act.
- **Safety stays:** P4 can only make decisions stricter; hard caps and the matrix floor always apply; a timeout, low confidence or a failed response check falls back to the normal rule.
- The settings are recorded on the run. Only Tamma Desktop or a plain local client in a benchmark folder may set them, never an agent.
- Normal folders keep the configured modes.

### Per-run record of Jev calls

Every Jev call of a run is recorded: the point, the mode and context mode, the answer (option id or probability only), whether it changed the outcome compared with the normal rule, tokens and cost. Read it with `tamma ai run jev-calls RUN_ID` (daemon call `decision.jev_calls`), next to the run's usage rows (`provider.usage.totals` with the run id).

## Usage, cost, and explanations

- TypeSafe Jev usage ($0.042 per million input tokens; output tokens are free) appears as its own `TypeSafe/Jev` line in **Usage & Limits**.
- Every evaluated decision is recorded locally and shown in plain English under **Recent decisions** (for example: *"Tamma judged this a small change (92%), so it used Claude Haiku."*), including whether it was applied, shown as a suggestion, compared in the background, overridden, or fell back to standard rules.

## Privacy and TypeSafe data handling

By accepting consent you agree that real code and text from your work are sent to TypeSafe and handled under **TypeSafe's published data terms**. Read them before enabling fast decisions. As documented by TypeSafe:

- TypeSafe states that **customer API data is not used to train models**.
- TypeSafe publishes a Data Processing Addendum (DPA) with a **72-hour breach notice** and **EU Standard Contractual Clauses (SCCs)**.
- **Retention uncertainty:** TypeSafe does **not** publish a standard retention period for API requests, and zero data retention is offered only on enterprise plans.
- **Region uncertainty:** TypeSafe does **not** document a regional processing or data-residency choice.

If your organisation requires guaranteed zero retention or a specific processing region, keep fast decisions turned off (or use the abstract privacy mode) unless you have an enterprise agreement with TypeSafe covering those terms.

## How to disable or remove everything

You can stop using fast decisions at any time:

- **Pause one point:** Switch that point to **Off** in **Decision points**.
- **Stop all requests immediately:** Select **Revoke consent** in **Setup & consent**. This stops every TypeSafe request immediately — including **Compare only** — even if your key is still saved in the keychain.
- **Delete your saved key:** Select **Remove key** (and confirm) in **Setup & consent** to delete the credential from your OS credential store.
