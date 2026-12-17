# Full Mode: Brain-Driven Flows — Product Specification

**Status:** Draft (pending owner decisions in Lawh)  
**Date:** 2026-12-17  
**Repos:** `Tam-ma/tamma-desktop` (Desktop), `Tam-ma/tamma` (`apps/tamma-elsa`, Brain/Elsa), `Tam-ma/tamma-brain` (Brain gateway & protocol)  
**Companion docs:** [Architecture](../architecture/FULL-MODE-BRAIN-DRIVEN.md) · [Epic D13 Stories](../stories/epic-D13/README.md) · [Repo Hygiene Contract](REPO-HYGIENE-CONTRACT.md)

---

## 1. Purpose and Owner Rules

In **Full mode** (`Engine::Full`, paid seats using the Elsa-backed Brain), Tamma Desktop had accumulated 49 hardcoded flow decisions—picking workflows by keyword, chaining requirements to work runs, holding runs on local gates, hardcoding retry/timeout loops, and triggering background repository checks on its own.

This specification defines the user-visible behavior once all flow control moves to Brain under four owner rules decided on 2026-12-17:

1. **Zero hardcoded flow logic in Desktop (Full mode).** Which flow runs, triggers, gates, step order, retries, timeouts, and whether to ask the user all come from Brain. Desktop executes directives locally and reports structured facts in receipts.
2. **Project onboarding is a Brain flow (`new-project`).** Adding a project notifies the Orchestrator, which starts Brain's `new-project` flow. The flow branches on project type and runs structured checks (git repository, remote, `AGENTS.md` / agent instructions, test/lint discovery, and `repo-hygiene` as one step of the flow). Desktop has no hardcoded trigger or schedule.
3. **The Orchestrator narrates every flow in chat, with Stop, Intervene, and Insist-Never-Force.** Every flow announces when it starts and what each step is doing. The user can stop or intervene at any time. For important steps (such as leaked secrets or high-risk actions), the Orchestrator explains why and may insist, but never forces.
4. **Test-command asks follow Action Catalog levels.** The test-command card does not hardcode `always_escalate`. Running tests (`test.run`) is level 30, which runs automatically at the default autonomy dial of 75. Tamma asks only when no test command is found, when the choice is ambiguous, when the user's dial is below 30, or when a previously pinned command changed on disk.

---

## 2. What the User Sees: Live Flow Narration

Every Full-mode flow—whether started from chat, an issue, a project-added event, or a Brain schedule—is narrated by the Orchestrator in the project's **main chat**. A flow never runs silently in the background without telling the user what started and what it is doing.

### 2.1 Flow Start Announcement

When Brain starts a flow, the Orchestrator posts a concise opening message in plain English stating:
- **Which flow started** (human-readable name, e.g., *New project check*, *Feature delivery*, *Bug investigation*).
- **Why it started** (e.g., *"You added the `acme-api` project"* or *"Starting work on issue #42"*).
- **What it will check or do next** (high-level outline, not raw internal IDs or JSON).

Example (work request):
> **Starting Feature delivery** for your request. I'll clarify any open questions, plan the change, run tests, review the diff, and check with you before delivering. You can say **stop** or jump in at any time.

Example (new project):
> **Starting New project check** for `acme-api`. I'll inspect the repository setup, git remote, agent instructions, test commands, and repository hygiene. You can stop or steer me at any time.

### 2.2 Per-Step Narration

As Brain advances through steps, the Orchestrator posts concise, plain-English step updates:
- **Step start:** What is happening right now (e.g., *"Checking repository setup and build files..."*, *"Running tests with `cargo test`..."*, *"Reviewing the changes..."*).
- **Step outcome:** Compact factual result (e.g., *"Tests passed (42 checks)."*, *"Found 2 hygiene gaps: `.env.local` is untracked and missing from `.gitignore`."*).
- **Retries or loops:** When Brain retries a step or routes back for repair, the Orchestrator says why in one sentence (e.g., *"Tests failed on 1 check; starting a repair pass."*).
- **Waiting for the user:** When Brain pauses on `AwaitHuman`, the Orchestrator presents the question or approval clearly in main chat (using Brain's prompt and options) rather than a generic *"Waiting for input"* notice.

Narration rules:
- **Plain English only:** No internal workflow slugs (`desktop-issue-cycle`), no Elsa bookmark IDs, no JSON dumps, and no copy-guard banned terms.
- **No spam:** Routine polling never posts chat messages; only state transitions (flow start, step start/finish, retry/branch, human wait, intervention, flow end) emit narration.
- **Mobile & CLI parity:** Narration is persisted as structured `ORC.MESSAGE.APPENDED` events in `tammad`, so Desktop, Mobile, and CLI show the exact same live narrative.

---

## 3. User Control: Stop and Intervene at Any Time

The user is always in charge of an active flow. Both controls are available in chat, in the Desktop run header/controls, and via CLI/Mobile.

### 3.1 Stop

The user can stop any running or paused flow at any time (clicking **Stop**, typing *"stop"* / *"cancel this"*, or running `tamma workflow cancel`).

What happens:
1. Desktop immediately aborts any in-flight local execution (AI provider turn, shell test/lint command, or local probe).
2. Desktop sends `POST /v1/workflows/cancel` to Brain so the server-side Elsa workflow instance (and any spawned child runs) terminates cleanly.
3. The Orchestrator posts a clear closing message summarizing:
   - Which step was stopped.
   - What work was already completed and preserved locally (e.g., branch/worktree kept intact).
   - Confirmation that no further steps (and no push/PR/merge) will run.
4. Brain does **not** restart or retry a user-stopped flow.

### 3.2 Intervene

At any time—while a step is actively running or while the flow is paused—the user can send a message in chat or trigger **Intervene** (e.g., *"Skip writing integration tests for now"*, *"Actually target the `release/2.0` branch"*, *"Don't touch `AGENTS.md`, focus on secrets only"*).

What happens:
1. The Orchestrator acknowledges the intervention immediately in chat (*"Got it — passing your instruction to the active flow..."*).
2. Desktop forwards the user's scrubbed instruction to Brain (`POST /v1/workflows/intervene`) and signals the active local step to pause at its next safe boundary (or interrupt immediately if the user explicitly redirects the current step).
3. Brain evaluates the intervention inside the running Elsa workflow and returns the updated next directive (adjusting the current step, skipping a step, replanning, or transitioning to a different flow).
4. The Orchestrator narrates the new direction (e.g., *"Skipping agent instructions setup and moving straight to repository hygiene."*) and continues without discarding prior progress.

---

## 4. Insist, Never Force

Some steps protect the user from serious mistakes—such as committing or keeping a tracked secret, leaving credentials unignored, shipping without verified tests, or taking an irreversible git action.

For steps Brain marks as **important (`insist`)**:

1. **Explain why first.** Before asking, the Orchestrator explains the concrete risk in plain English and highlights the recommended safe action.
   > **Important: Possible secret tracked in git.** I found 1 secret file already tracked in this repository. Leaving it tracked means credentials can be pushed or exposed in history and should be rotated. **Recommended:** untrack it and add it to `.gitignore` now.
2. **Insist once if declined.** If the user clicks **Skip / Decline** on an `insist` prompt, the Orchestrator does not silently comply on the first click—it pushes back **once**, clearly restating the consequence and asking for explicit confirmation:
   > Skipping this leaves the tracked secret in your repository, where a future commit or push could expose it. Are you sure you want to skip fixing this for now?
   > - **Fix it now (Recommended)**
   > - **Yes, skip anyway**
3. **Never force.** If the user confirms they want to skip/decline after the pushback, the Orchestrator respects their decision immediately, records their explicit acknowledgement, and moves on to the next step. It never loops forever, never overrides the user's choice, and never nags again for the same step in that run.

**Boundary with hard privacy/secret transmission rules:** "Never force" governs actions on the user's workspace and workflow choices. Tamma still never transmits source code, file paths, or secrets to Brain, and `git-commit-push` still refuses to execute a `push` containing a detected secret file (per [REPO-HYGIENE-CONTRACT.md](REPO-HYGIENE-CONTRACT.md)). In that case, Tamma explains why it will not push the secret itself and hands control back to the user so they can fix it or manage git manually.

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
| **Project type: Code / Monorepo** | Runs test & lint command discovery following §6 (Action Catalog levels). | Auto-selects unambiguous manifest command at dial ≥ 30 with narration, or asks if missing/ambiguous. |
| **Project type: Docs-only / Config-only** | Skips test-command setup entirely; narrates why. | *"This looks like a docs-only repository, so I'm skipping test-command setup."* |
| **Repository hygiene (`repo-hygiene` step)** | Runs inside `new-project` for git projects: scans for staged/tracked secrets, generated artifacts, and local files missing from `.gitignore`. Uses **Insist, never force** (§4) if secrets are detected. | *"Running repository hygiene check..."* → reports clean, proposes `.gitignore`/untrack fixes, or insists on addressing tracked/staged secrets. |
| **Recurring hygiene schedule** | Managed by Brain (not Desktop). Registered/activated by Brain policy (or user opt-in — see Open Decisions in Architecture doc) and automatically paused if the project is removed. | *"Setup complete. Weekly hygiene checks are scheduled"* (or *"enable weekly checks?"* per owner choice). |

### 5.2 Re-running or Removing a Project

- **Opening a project** fires a `project_opened` trigger to Brain; Brain decides whether any check is due (no hardcoded 10-minute cooldown in Desktop).
- **Removing a project** fires a `project_removed` trigger to Brain; Brain pauses/deletes any server-owned schedules for that project.
- **Manual check** (e.g., user says *"Run a project check"* or *"Check repo hygiene"*) starts Brain's flow directly through the Orchestrator with full narration.

---

## 6. Test-Command Confirmation Rules (Action Levels)

The test-command confirmation flow no longer hardcodes `always_escalate: true` and no longer blocks every Full-mode or standalone Brain run with a mandatory card.

### 6.1 Rule Matrix

`test.run` is **level 30** in Tamma's Action Catalog. Default autonomy dial is **75**.

| Discovery State | Autonomy Dial | Behavior |
|---|---|---|
| Confirmed test command already recorded & pin intact | Any dial ≥ 30 | Runs automatically; narrated in chat. |
| Unconfirmed, **single unambiguous** command found in project manifest (e.g., `Cargo.toml` → `cargo test`, `package.json` → `npm test`), pin intact | **≥ 30** (incl. default 75) | **Runs automatically** without a blocking card; Orchestrator narrates which command is used and lets the user stop or change it. |
| Unconfirmed, **single unambiguous** command found in manifest | **< 30** (e.g., dial 25) | Asks the user to confirm before running (respects local dial). |
| **No test command found** in manifests | Any dial | Brain emits `AwaitHuman` asking the user to enter a test command or decline/skip. |
| **Ambiguous candidates** (e.g., multiple test scripts or workspace runners with no clear single default) | Any dial | Brain emits `AwaitHuman` listing the discovered choices so the user picks one. |
| Previously confirmed/pinned command **changed on disk** since base commit | Any dial | Asks the user (security pin guard: an agent-edited test script never auto-runs). |
| Docs-only / non-code project | Any dial | Brain skips test-command requirement entirely. |

Lint commands follow the exact same rule: an unambiguous manifest-discovered lint command runs automatically at dial ≥ 30 (with narration); ambiguous or missing lint commands follow Brain's policy without blocking unrelated work.

---

## 7. Acceptance Criteria

1. **AC-1 · Zero hardcoded flow routing in Full mode.** Starting work from chat, an issue, or CLI in Full mode never selects a playbook by local keyword matching, never restricts Brain to 3 hardcoded `tamma-ai.*` names, and never chains two separate Brain runs locally to run requirements before work.
2. **AC-2 · Live narration for every flow.** Every Full-mode flow posts a plain-English start message and step-by-step updates in the project's main chat (visible in Desktop, CLI, and Mobile). No flow runs silently.
3. **AC-3 · Stop works at any step.** Triggering Stop during a running or paused step aborts local execution within 2 seconds, cancels the Brain run (`POST /v1/workflows/cancel`), narrates the clean stop, and never auto-restarts.
4. **AC-4 · Intervene steers active runs.** Sending an intervention while a flow is active reaches Brain (`POST /v1/workflows/intervene`), adjusts or skips/replans the flow without discarding prior state, and narrates the change in chat.
5. **AC-5 · Insist, never force.** When Brain marks a wait as `insist` (e.g., tracked/staged secret), the Orchestrator explains why, pushes back exactly once if the user declines, and accepts a confirmed decline with recorded acknowledgement without looping or forcing.
6. **AC-6 · `new-project` flow on project add.** Adding a project triggers the Orchestrator, which fires `project_added` to Brain and runs `new-project`. All branches (empty, non-git, git without remote, git with remote, code/monorepo, docs-only) execute correctly with `repo-hygiene` as a step and zero Desktop-created schedules.
7. **AC-7 · Action-level test command.** `test_command.rs` has no `always_escalate: true`. At dial 75, an unambiguous manifest-discovered test command runs without a confirmation card and is narrated in chat. When no command is found or candidates are ambiguous, Brain asks the user via `AwaitHuman`.
8. **AC-8 · Brain-owned retries, timeouts, and waits.** Desktop honours `StepDirective.max_retries`, `timeout_ms`, `poll_interval_ms`, and `AwaitHumanDirective.expires_at_ms` from Brain, and obeys the owner-approved recovery cap on lost instances (no infinite restart loop).
9. **AC-9 · Privacy boundary intact.** No source code, file paths, file names, raw diffs, or secret values are added to any wire request or receipt sent to Brain. All new fact structures use closed enums, booleans, counts, or SHA-256 digests.
10. **AC-10 · No regression to Lite or Local modes.** Free seats (`Engine::Lite`), paid seats explicitly selecting Lite, and offline Local-only workflows continue working without breaking changes.

---

## 8. Out of Scope

- **Tamma AI Lite (`Engine::Lite` / `tamma-brain-lite`):** Continues using its static reference pack over v1/v2 protocol. Protocol v3 is negotiated via header/capabilities so Lite is unaffected.
- **Offline / Local-only mode (Basic Local Orc):** Unsubscribed or offline users continue running local workflows (`adl.issue-to-pr`, local `repo-hygiene`) when Brain is disabled.
- **SaaS-only server workflows (`CellPool::Saas`):** Server-side GitHub Actions / SaaS tenant workflows are outside this spec except where they share `BrainCellDtos.cs` or `TenantScheduledTriggerService`.
- **New Mobile UI chrome:** Mobile displays chat narration and `AwaitHuman` prompts through the existing `tammad` event stream; custom mobile-only flow editors are out of scope.
- **Relaxing the zero-code privacy boundary:** Source code, repo paths, and secrets remain strictly on-device.
