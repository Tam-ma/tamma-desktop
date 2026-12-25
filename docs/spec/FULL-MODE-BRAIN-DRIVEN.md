# Full Mode: Brain-Driven Flows — Product Specification

**Status:** Ready for implementation (Owner choices #1 and #2 decided in Lawh on 2026-12-17)  
**Date:** 2026-12-17  
**Repos:** `Tam-ma/tamma-desktop` (Desktop), `Tam-ma/tamma` (`apps/tamma-elsa`, Brain/Elsa), `Tam-ma/tamma-brain` (Brain gateway & protocol)  
**Companion docs:** [Architecture](../architecture/FULL-MODE-BRAIN-DRIVEN.md) · [Epic D14 Stories](../stories/epic-D14/README.md) · [Repo Hygiene Contract](REPO-HYGIENE-CONTRACT.md)

---

## 1. Purpose and Owner Rules

In **Full mode** (`Engine::Full`, paid seats using the Elsa-backed Brain), Tamma Desktop had accumulated 49 hardcoded flow decisions—picking workflows by keyword, chaining requirements to work runs, holding runs on local gates, hardcoding retry/timeout loops, and triggering background repository checks on its own.

This specification defines the user-visible behavior once all flow control moves to Brain under four owner rules decided on 2026-12-17:

1. **Zero hardcoded flow logic in Desktop (Full mode).** Which flow runs, triggers, gates, step order, retries, timeouts, recovery, completion/delivery verdicts, and whether to ask the user all come from Brain. Desktop executes directives locally, enforces local execution-safety invariants (sandbox confinement, secret-push refusal), and reports structured facts and refusals in receipts.
2. **Project onboarding is a Brain flow (`new-project`).** Adding a project notifies the Orchestrator, which starts Brain's `new-project` flow. The flow branches on project type and runs structured checks (git repository, remote, `AGENTS.md` / agent instructions, test/lint discovery, and `repo-hygiene` as one step of the flow). Desktop has no hardcoded trigger or schedule.
3. **The Orchestrator narrates every flow in chat, with Stop, Intervene, Insist-Never-Force, and Interruption Follow-Up.** Every flow announces when it starts and what each step is doing. The user can stop or intervene at any time. For important steps (such as leaked secrets or high-risk actions), Brain explains why and may insist, but never forces. When the user stops, cancels, or skips a flow or step, Tamma records it as an event and later asks whether to continue or leave it—never resuming on its own.
4. **Test-command asks separate command selection from action authorization.** The test-command card does not hardcode `always_escalate`. Command selection asks only when no test command is found or the choice is ambiguous; action authorization follows Action Catalog levels (`test.run` is level 30, which runs on its own at default dial 75 once safely discovered and pinned inside confinement).

---

## 2. What the User Sees: Live Flow Narration

Every Full-mode flow—whether started from chat, an issue, a project-added event, or a pull-triggered check—is narrated by the Orchestrator in the project's **main chat**. A flow never runs silently in the background without telling the user what started and what it is doing.

### 2.1 Flow Start Announcement

When Brain starts a flow, the Orchestrator posts a concise opening message in plain English stating:
- **Which flow started** (human-readable name, e.g., *New project check*, *Feature delivery*, *Bug investigation*).
- **Why it started** (e.g., *"You added the `acme-api` project"* or *"Starting work on issue #42"*).
- **What it will check or do next** (high-level outline, not raw internal IDs or JSON).

Example (work request):
> **Starting Feature delivery** for your request. I'll clarify any open questions, plan the change, run tests, review the diff, and check with you before delivering. You can say **stop** or jump in at any time.

Example (new project):
> **Starting New project check** for `acme-api`. I'll inspect the repository setup, git remote, agent instructions, test commands, and repository hygiene. You can stop or steer me at any time.

### 2.2 Per-Step Narration & Concurrent Runs

As Brain advances through steps, the Orchestrator posts concise, plain-English step updates:
- **Step start:** What is happening right now (e.g., *"Checking repository setup and build files..."*, *"Running tests with `cargo test`..."*, *"Reviewing the changes..."*).
- **Step outcome:** Compact factual result (e.g., *"Tests passed (42 checks)."*, *"Found 2 hygiene gaps: `.env.local` is untracked and missing from `.gitignore`."*).
- **Retries or loops:** When Brain retries a step or routes back for repair, the Orchestrator says why in one sentence (e.g., *"Tests failed on 1 check; starting a repair pass."*).
- **Waiting for the user:** When Brain pauses on `AwaitHuman`, the Orchestrator presents the question or approval clearly in main chat (linked directly to the waiting run so replying inline answers that exact wait) rather than a generic *"Waiting for input"* notice.
- **Multiple active runs:** When more than one flow is active in the same project, each narration message labels which run it belongs to (e.g., `[New project check]` vs `[Issue #42]`), and answering a wait or typing a stop/intervention targets the right run—asking which run the user meant if ambiguous.

Narration rules:
- **Plain English only:** No internal workflow slugs (`desktop-work`), no Elsa bookmark IDs, no JSON dumps, and no copy-guard banned terms.
- **No spam:** Routine polling never posts chat messages; only state transitions (flow start, step start/finish, retry/branch, human wait, intervention, flow end) emit narration.
- **Mobile & CLI parity:** Narration is persisted using the existing `ORC.MESSAGE.APPENDED` chat envelope (`projectId`, `text`, `author`, `messageId`, `runId`), so Desktop, Mobile, and CLI render the exact same live narrative.

---

## 3. User Control: Stop, Intervene, and Interruption Follow-Up

The user is always in charge of an active flow. Both controls are available in chat, in the Desktop run header/controls, and via CLI/Mobile.

### 3.1 Stop

The user can stop any running or paused flow at any time (clicking **Stop**, typing *"stop"* / *"cancel this"*, or running `tamma workflow cancel`).

What happens:
1. Desktop immediately cancels the run's execution token and signals active local execution (AI provider turn, shell test/lint command, or local probe) to stop cleanly.
2. Desktop sends `POST /v1/workflows/cancel` to Brain so the server-side Elsa workflow instance (and any spawned child runs) terminates cleanly.
3. Desktop records a durable interruption event (§3.3) capturing what was stopped and what remained undone.
4. The Orchestrator posts a clear closing message summarizing which step was stopped, what work was preserved locally (e.g., branch/worktree kept intact), and confirmation that no further steps (and no push/PR/merge) will run.
5. Neither Desktop nor Brain ever auto-restarts or auto-resumes a user-stopped flow.

### 3.2 Intervene

At any time—while a step is actively running or while the flow is paused—the user can send a message in chat or trigger **Intervene** (e.g., *"Skip writing integration tests for now"*, *"Actually target the `release/2.0` branch"*, *"Don't touch `AGENTS.md`, focus on secrets only"*).

What happens:
1. The Orchestrator acknowledges the intervention immediately in chat (*"Got it — passing your instruction to the active flow..."*).
2. Desktop forwards the user's scrubbed instruction to Brain (`POST /v1/workflows/intervene`) and signals the active local step to pause at its next safe boundary (or interrupt immediately if the user explicitly redirects the current step).
3. Brain evaluates the intervention inside the running Elsa workflow and returns the updated next directive (adjusting the current step, skipping a step, replanning, or transitioning to a different flow).
4. If the intervention skips a step, Desktop records a durable skip event (§3.3).
5. The Orchestrator narrates the new direction (e.g., *"Skipping agent instructions setup and moving straight to repository hygiene."*) and continues without discarding prior progress.

### 3.3 Recording Stopped, Cancelled, and Skipped Work (Follow-Up, Never Auto-Resume)

Whenever the user **stops**, **cancels**, or **skips** a flow or an individual step (via Stop, chat cancel, mid-run Intervene skip, or declining an optional / `insist` step), Tamma records a structured event capturing:
- **Who** made the decision (the user / principal).
- **Which flow and step** were stopped, cancelled, or skipped.
- **When** it happened.
- **The reason**, if the user gave one (omitted when none was given).
- **What was left undone** (remaining steps and any preserved local state, such as an unpushed branch or unresolved hygiene gaps).

Later—for example, on the **next chat message** in that project or before the **next flow starts**—the Orchestrator checks for open unresolved interruption events and asks the user in plain English whether to **continue** or **leave it**:
> Earlier you stopped **New project check** before **Repository hygiene** (reason: *"in a hurry before standup"*). Remaining: repository hygiene scan and onboarding summary. Would you like to **continue where it left off**, or **leave it undone**?

Rules for follow-up:
- **Never resumes on its own.** Tamma must never automatically restart or resume a stopped, cancelled, or skipped flow or step without explicit user confirmation.
- **Respects "leave it".** If the user chooses to leave it undone, Tamma marks the interruption resolved and stops asking about it (while keeping the historical record in the audit log).
- **No nagging.** If the user ignores the reminder to ask an unrelated question, the Orchestrator does not repeat the reminder on every message in the same session.

---

## 4. Insist, Never Force

Some steps protect the user from serious mistakes—such as committing or keeping a tracked secret, leaving credentials unignored, shipping without verified tests, or taking an irreversible git action.

For important steps where Brain wants to insist:

1. **Explain why first.** Brain supplies the plain-English explanation of the concrete risk and recommends the safe action.
   > **Important: Possible secret tracked in git.** I found 1 secret file already tracked in this repository. Leaving it tracked means credentials can be pushed or exposed in history and should be rotated. **Recommended:** untrack it and add it to `.gitignore` now.
2. **Brain decides whether to insist.** If the user declines, Desktop sends the decline to Brain (Desktop never hardcodes a local pushback count). Brain decides whether to send a follow-up `AwaitHuman` prompt explaining the concrete consequence and asking for explicit confirmation:
   > Skipping this leaves the tracked secret in your repository, where a future commit or push could expose it. Are you sure you want to skip fixing this for now?
   > - **Fix it now (Recommended)**
   > - **Yes, skip anyway**
3. **Never force.** Once the user confirms they want to skip/decline, Brain respects their choice immediately, records the acknowledgement, and moves on to the next step (while Desktop records the skipped step per §3.3). Brain never overrides the user's decision or traps them in a loop.

**Boundary with hard execution-safety invariants:** "Never force" governs workflow choices on the user's workspace. Desktop still enforces local execution-safety invariants: it never transmits source code, file paths, or secrets to Brain, never bypasses sandbox confinement, and `git-commit-push` refuses to push a commit range containing a detected secret file (per [REPO-HYGIENE-CONTRACT.md](REPO-HYGIENE-CONTRACT.md)), reporting the refusal as a receipt fact (`blocked-secret`) so Brain and the Orchestrator explain why and hand control back to the user.

---

## 5. The New-Project Flow (`new-project`)

Adding a project to Tamma Desktop no longer kicks off a hardcoded local `repo-hygiene` job or silently registers a local Monday 09:00 UTC cron job. Instead:

1. Adding a project notifies the **Orchestrator**.
2. The Orchestrator fires a `project_added` trigger to **Brain** and opens narration in that project's chat.
3. Brain runs the **`new-project`** workflow, starting with a local project inspection step, then branching based on what was found.

### 5.1 What the Flow Checks and How It Branches

| Project Fact Detected | How `new-project` Branches | What the User Sees |
|---|---|---|
| **Empty folder** (no files, no git) | Short branch: offers git init / starter setup or skip; skips test discovery and hygiene. | *"This folder is empty. Want me to initialize git here, or skip setup until you add files?"* |
| **Not a git repository** (has files, no `.git`) | Offers to initialize git (user may accept or skip). Skips remote and git-history hygiene checks if user keeps it non-git; still checks agent instructions and tooling. | *"This project isn't a git repository yet. Initializing git lets Tamma work safely in isolated branches. Initialize git, or continue without git?"* |
| **Git repository, no remote** | Narrates local-only git status and explains that PRs/pushes require a remote later (non-blocking info or optional prompt). Continues with instructions, test discovery, and `repo-hygiene`. | *"Git is initialized on `main`, with no remote configured yet. I'll work locally until you add a remote."* |
| **Git repository with remote** | Verifies default branch and clean working context; proceeds through instructions, test discovery, and `repo-hygiene`. | *"Found git repository with remote configured (default branch `main`)."* |
| **Agent instructions** (`AGENTS.md`, `CLAUDE.md`, `.cursorrules`, etc.) | If present: narrates that instructions were found and will be respected. If absent: offers to generate a starter `AGENTS.md` from project manifests (user can accept or skip). | *"No `AGENTS.md` or agent instructions file found. Want me to draft one based on your project structure, or skip?"* |
| **Project type: Code / Monorepo** | Runs test & lint command selection following §6. | Auto-selects an unambiguous base-pinned manifest command with narration, or asks if missing/ambiguous. |
| **Project type: Docs-only / Config-only** | Skips test-command setup entirely; narrates why. | *"This looks like a docs-only repository, so I'm skipping test-command setup."* |
| **Repository hygiene (`repo-hygiene` step)** | Runs inside `new-project` for git projects: scans for staged/tracked secrets, generated artifacts, and local files missing from `.gitignore`. Any fix—including secret fixes—generates a fingerprinted proposal, asks via **Insist, never force** (§4) when secrets are detected, and applies only if the approved fingerprint still matches on disk. | *"Running repository hygiene check..."* → reports clean, proposes `.gitignore`/untrack fixes, or insists on addressing tracked/staged secrets. |
| **Ongoing hygiene (on pull)** | No weekly cron or recurring schedule prompt. Ongoing `repo-hygiene` is triggered only when new commits arrive on the project's local branch from a pull (see §5.2). | No weekly-schedule prompt; onboarding finishes cleanly with the summary. |

### 5.2 Pull-Triggered Hygiene, Project Open, and Project Removal

- **On pull (live):** Whenever a project's local branch receives new commits from a pull (`git pull` or `git fetch` + merge/rebase—whether run by the user, an IDE, or Tamma), Desktop sends a fact-only `repo_pulled` trigger to Brain (counts and closed booleans only, such as commits received and whether tracked or ignore-relevant files changed; never paths or diffs), excluding any commits already covered by an open user-stopped hygiene interruption. Brain decides whether a `repo-hygiene` run is needed—skipping silently when nothing hygiene-relevant changed, collapsing rapid repeated pulls, never overlapping an already-running check, and retaining a follow-up for that checkout if a relevant pull arrives mid-scan so Brain evaluates it once the active scan completes (never dropping a relevant pull)—and narrates the check in chat whenever it runs.
- **Pulls while the app was closed (on project open):** When the user opens a project, Desktop checks whether new commits arrived on the local branch since the last checked commit (`last_hygiene_head_oid`) using the same stopped-interruption guard. If so, Desktop fires the same fact-only `repo_pulled` trigger so Brain evaluates those incoming commits the exact same way; otherwise `project_opened` fires with no unnecessary check. A user-stopped hygiene check is followed up **only** through the interruption prompt (§3.3: *continue or leave it*), never silently re-triggered by a live pull or project open.
- **Removing a project** fires a `project_removed` trigger to Brain; Brain cancels any pending queued work for that project.
- **Manual check** (e.g., user says *"Run a project check"* or *"Check repo hygiene"*) starts Brain's flow directly through the Orchestrator with full narration.

---

## 6. Test-Command Rules: Command Selection vs. Action Authorization

The test-command flow separates two distinct questions that were previously tangled behind a hardcoded `always_escalate: true`:

### 6.1 Command Selection (Brain's Flow Decision)

Which command checks this project?
- **Confirmed command on record & pin intact:** Brain selects it with no selection prompt.
- **Single unambiguous manifest command discovered at the pinned base commit & pin intact** (e.g., `Cargo.toml` → `cargo test`, `package.json` → `npm test`): Brain selects it automatically with narration (*"Using `cargo test` from `Cargo.toml` — say stop or change anytime"*). **No selection card is shown.**
- **No test command found** in manifests, **ambiguous candidates** (multiple distinct test commands/runners with no single primary), or **pin broken** (manifest/script changed since base commit): Brain emits `AwaitHuman` asking the user to pick, type, or skip a test command.
- **Docs-only / non-code project:** Brain skips test-command selection entirely.

### 6.2 Action Authorization & Confinement (`test.run` Level 30)

May Tamma execute the selected test command without asking?
- `test.run` is **level 30** in the Action Catalog (default autonomy dial is **75**).
- Desktop reports the user's autonomy dial setting to Brain and performs **no local dial check and enforces no local dial floor** in Full mode (Owner decision, 2026-12-17, Lawh). **Brain** compares `test.run` (level 30) against the user's reported dial:
  - **At dial ≥ 30 (including default 75):** Brain authorizes direct execution with narration—no confirmation card, no `always_escalate: true`.
  - **At dial < 30 (e.g., dial 25):** Brain emits `AwaitHuman` asking the user before executing the check.
- **Desktop execution safety (pin integrity & confinement):** A safely discovered, base-commit-pinned manifest command (read from tracked manifests at `resolved_base_oid`—never from agent-edited working-tree files, symlinks, or repo overrides—and matching a known test runner) executes **only while confinement holds** (verified sandbox, or on an unsandboxed host only while the worktree matches the base commit). If confinement fails or the pin breaks, Desktop **refuses immediately** and reports the refusal fact to Brain—confinement and pin integrity are never bypassed at any dial.

Lint commands follow the exact same separation: unambiguous base-pinned manifest lint commands are eligible for level 30 inside confinement; missing or ambiguous lint commands follow Brain's policy without blocking unrelated work.

---

## 7. Acceptance Criteria

1. **AC-1 · Zero hardcoded flow routing in Full mode.** Starting work from chat, an issue, or CLI in Full mode never selects a playbook by local keyword matching, never restricts Brain to hardcoded `tamma-ai.*` names, and never chains two separate Brain runs locally to run requirements before work.
2. **AC-2 · Live narration for every flow.** Every Full-mode flow posts a plain-English start message and step-by-step updates in the project's main chat using the canonical chat envelope (`projectId`, `author`, `text`, `runId`, and `tamma_ai.waiting` for wait answers), with clear run disambiguation when multiple runs are active. No flow runs silently.
3. **AC-3 · Stop works at any step.** Triggering Stop during a running or paused step cancels the run's execution token, cleanly tears down active local execution, cancels the Brain run (`POST /v1/workflows/cancel`), narrates the clean stop, and never auto-restarts.
4. **AC-4 · Intervene steers active runs.** Sending an intervention while a flow is active reaches Brain (`POST /v1/workflows/intervene`), adjusts or skips/replans the flow without discarding prior state, and narrates the change in chat.
5. **AC-5 · Insist, never force (Brain-driven).** When a user declines an important wait, Desktop reports the decline to Brain; Brain decides whether to insist by sending a follow-up `AwaitHuman` prompt explaining the risk, and advances cleanly once the user confirms they want to skip—never forcing or hardcoding a pushback counter in Desktop.
6. **AC-6 · `new-project` flow on project add & pull-triggered ongoing hygiene.** Adding a project triggers the Orchestrator, which fires `project_added` to Brain and runs `new-project`. All branches (empty, non-git, git without remote, git with remote, code/monorepo, docs-only) execute correctly with `repo-hygiene` (including fingerprinted proposal approval before applying secret or gap fixes) as a step and zero cron schedules in Desktop or Brain. Ongoing hygiene is triggered by `repo_pulled` (live pulls by user, IDE, or Tamma, and offline pulls detected on project open), with Brain skipping irrelevant pulls, collapsing rapid pulls, never overlapping an active check, and narrating when it runs.
7. **AC-7 · Separated test-command selection and Brain-decided level-30 authorization.** `test_command.rs` has no `always_escalate: true`. Desktop reports the user's autonomy dial setting with zero local dial check in Full mode; Brain authorizes an unambiguous base-commit-pinned manifest test command directly (`test.run`, level 30) when dial ≥ 30 (including default 75) and emits `AwaitHuman` when dial < 30, missing, or ambiguous. Desktop enforces pin integrity and confinement unconditionally, refusing broken pins or failed confinement regardless of dial.
8. **AC-8 · Brain-owned retries, timeouts, recovery, and completion/delivery verdicts.** Desktop honours `StepDirective.max_retries`, `timeout_ms`, `poll_interval_ms`, and `AwaitHumanDirective.expires_at_ms` from Brain; Desktop performs transport-only HTTP retries when Brain is unreachable and never auto-restarts lost/failed runs on its own; Brain makes all completion, review, verification, and delivery verdicts from Desktop's reported facts.
9. **AC-9 · Privacy boundary intact.** No source code, file paths, file names, raw diffs, or secret values are added to any wire request or receipt sent to Brain. All new fact structures use closed enums, booleans, counts, or SHA-256 digests.
10. **AC-10 · No regression to Lite or Local modes.** Free seats (`Engine::Lite`), paid seats explicitly selecting Lite, and offline Local-only workflows continue working without breaking changes.
11. **AC-11 · Stopped, cancelled, and skipped work is recorded and followed up without auto-resuming.** Stopping, cancelling, or skipping any flow or step records an event with actor, flow/step, timestamp, optional reason, and what was left undone. At a later chat turn or next flow start, the Orchestrator checks open events and asks the user whether to continue or leave it—never resuming automatically, and stopping follow-up once the user chooses to leave it.

---

## 8. Out of Scope

- **Tamma AI Lite (`Engine::Lite` / `tamma-brain-lite`):** Continues using its static reference pack (`issue-to-pr`, `bugfix-fast`) over v1/v2 protocol. Protocol v3 is negotiated via header and capability flag (`full_v3`) so Lite is unaffected.
- **Offline / Local-only mode (Basic Local Orc):** Unsubscribed or offline users continue running local workflows (`adl.issue-to-pr`, local `repo-hygiene`) when Brain is disabled.
- **SaaS-only server workflows (`CellPool::Saas`):** Server-side GitHub Actions / SaaS tenant workflows are outside this spec except where they share `BrainCellDtos.cs`.
- **New Mobile UI chrome:** Mobile displays chat narration and `AwaitHuman` prompts through the existing `tammad` event stream; custom mobile-only flow editors are out of scope.
- **Relaxing the zero-code privacy boundary:** Source code, repo paths, and secrets remain strictly on-device.

---

## 9. Text a Step Keeps on This Computer (`output.local`)

A flow may name fields of a step's reply that later steps or a question need but the server must not see. Desktop checks them here and never sends them. A receipt says at most that the step's output is invalid.

- **Caps.** Each field has `max_items` (1 to 100: a list), `max_chars` (1 to 10,000: a text, or each entry of a list), or both. A reply over a cap, or without the field, gets the step's repair turns. After them the step fails with `output_invalid`. An empty text or list is allowed in a reply, except an empty `summary`; what a question does with one is below. A list with only `max_items` has no cap on its entries, so its declaration never counts as too large: whether it fits in what is kept is decided on the saved output.
- **What decides.** The saved output, not the reply: a later step reads the saved one. Desktop keeps 64 KiB of a step's output. If a field is not whole in it, the step fails with `output_invalid`, and that output is dropped with its copies: the run's last result and the file of a large one. This holds however the step ends, also when the turn that should correct the reply fails. It is decided right after the turn, before the step's later calls (a commit, a push).
- **Refused before any call, with `output_invalid`:** local caps that together are more than 64 KiB; a field in both `report` and `local`; and the names a saved result has for itself: `status`, `data`, `files`, `full_json_path` and `data_omitted_inline`. `summary` is refused in `report` but allowed in `local`, where as a text it is the result's own summary.
- **Refused before any call, with `unsupported`:** `local.sections` and `local.documents`. Nothing says what a reply must contain to have them, so Desktop cannot check them. Steps with `seats` or `for_each` cannot declare an output yet either.
- **Where it is kept.** In Tamma's database on this computer, with the work item: the newest 32 step outputs, and the start of the last step's result. A step result over 64 KiB is also written to a file in the run's folder. There is no time limit. The text is in no log line and no event. A refused field is logged by its name only.
- **What the server gets instead.** Hashes under a random key that Desktop makes for each run, keeps on this computer and deletes when the run ends (HMAC-SHA256). Equal output has an equal hash within a run, which is all the server compares, and nobody without the key can find a short text by trying. This holds for every lock, `match` and `sha256` report field, also of steps without local fields. The document of a step with local fields has the same kind of hash and the fixed length 1; when the output was dropped, its hash is 64 zeros. A run that began before Desktop had these keys sent the plain hash, and the server still holds it. For such a run Desktop accepts that hash for the same output, and a `match` step says it back unchanged, because the server takes no other value.
- **What the person sees.** A run that ends on a step with local fields shows a fixed sentence in the chat instead of the reply. The plan's tasks, the replies to the ask check and the open findings that Desktop shows are read without the local fields. When a declaration is refused with `output_invalid`, the chat says that the workflow is at fault, and names the field.
- **Questions.** A question that would show nothing is not asked: a `questions_from` list that is empty or has an entry without text, or a `question_fill` whose stage fields are all empty. The run is told `missing_stage_output`. One empty field among others is allowed.
- **No repair turn for steps Desktop runs itself** (`sync` and the triage stages): their reply is not a model's alone, so there is nothing for a model to correct. Such a step fails at once.

## 10. A Commit Step With Nothing to Commit (`nothing_to_do`)

Desktop reports `action_outcome: nothing_to_do` only for the action `commit`, only when git has nothing new, and only when the step's `accepts_action_outcomes` names it. The receipt stays `failed` with `git_action.nothing_to_commit`. If the gateway refuses it with a 400 `bad_request`, the same receipt goes once more without the value.

Desktop's own record of the step says `nothing_to_do`, not `failed`. So a run that the flow takes on from there and the server calls completed posts its result and ends its work. No screen shows the status of a single step. A push after such a step still needs a new approval.
