# Story D5-2: Multi-Project Sidebar, Scratch & Workflow Inbox

Status: drafted

## User Story

As a **developer juggling autonomous work across several repositories and ad-hoc ideas**,
I want a multi-project sidebar with icons/pinning, durable scratch workspaces with **Turn into project**, and a Workflow Inbox with ten state pills, decision badges, pin/snooze/settle/archive, and unread watermarks,
So that I can find the work that needs attention quickly without losing scratch history, hiding active failures/decisions, or reading a noisy per-event feed.

## Priority

P0 — This is the Desktop navigation and attention model. Every canvas/inspector depends on project/workflow selection, and the CLI/Mobile contracts need the same inbox semantics.

## Scope

- Implement the **fully collapsible Left Navigation Sidebar** (`⌘B` hides nav completely to `0 px` — zero residual icon rail) structured as: `Scratch` + **Active Projects** (**strictly 1 continuous main `orc` thread per project** with activity/decision indicators) + collapsible **Completed Projects** section (**manually flagged** by the user, 1-click re-activatable) + T3 Code-style **Bottom Bar** for **Settings (`Config Studio`)**, **Usage / Quotas**, **Tasks**, and **Reading Room** (hiding cleanly with the sidebar while keeping Usage/Settings reachable via top-bar pill & `⌘K`).
- Implement project registration, custom/fallback icons, pinning/reordering, and safe removal.
- Implement durable project-less scratch workspaces and governed, crash-safe promotion to new/existing Git projects while retaining workflow identity/history.
- Implement the canonical ten-state Workflow Inbox, pinning/snoozing/settling/archiving, pending-decision badges and shared read watermarks.
- Expose lightweight summary subscriptions, filters, stable pagination and keyboard-accessible project/workflow navigation.

Out of scope: central canvas/Composer details (D5-3), diff/PR views (D5-4), rich visual design polish (D6), arbitrary remote avatar fetching, and deleting source repositories on project removal.

## Canonical inbox state pills

Exactly ten display states are supported: **Queued, Running, Waiting, Decision, Paused, Failed, Completed, Settled, Snoozed, Archived**.

- **Waiting** means blocked on external/non-human progress such as CI, a quota reset or a held trigger; **Decision** specifically means at least one pending human decision.
- **Completed** is terminal but not yet user-settled. **Settled** is the user's deliberate close-out of terminal work; neither deletes history.
- **Snoozed** changes attention/notification presentation only; it never pauses execution or resolves a decision. A resolver precedence keeps active failure/decision/running information visible even while snooze metadata remains.
- **Archived** hides settled history from the default inbox. Active work must be stopped/completed and settled before archive.
- **Pinned** is orthogonal ordering metadata, not an eleventh state.

## Acceptance Criteria

1. **Left Nav (1 `orc` thread per project, Active + manually flagged Completed, T3-style Bottom Bar, full collapse).** Users can add local Git repositories by canonical path, validate ownership/readability and daemon registration, assign a local icon/accent or deterministic initials fallback, pin and reorder them, and see active sub-thread/decision/unread summaries for each project's single main `orc` thread. Users can manually flag/unflag any project into a collapsible **Completed** section (never auto-hidden). A compact T3 Code-style bottom bar inside the Left Nav surfaces **Settings (`Config Studio`)**, **Usage/Quotas**, **Tasks**, and **Reading Room**; collapsing the Left Nav (`⌘B`) hides the entire sidebar completely (`0 px`) with zero permanent rail left behind. Preferences survive restart; removing a project unregisters it only after active-work checks and never deletes the repository or its event history.
2. **Sidebar subscriptions are lightweight and current.** Closed/active project groups subscribe only to summary deltas, not transcripts/diffs/PTY streams. Provider/account or theme accents do not obscure project identity, and summaries converge after daemon reconnect/snapshot without duplicate projects or phantom unread/decision counts.
3. **Scratch workspaces are first-class durable work.** A user can create/reopen a project-less scratch workflow with daemon-owned files, Chat, attachments, typed intent/issue anchor, provider/account usage and normal decisions. Files live under `TAMMA_HOME/scratch/<workflow-id>`, history survives app/daemon restart, and scratch work follows the same tool/governance/attachment limits as project work.
4. **Turn into project preserves identity and uncommitted work.** Promotion lets the user create a new Git project or select an eligible registered project/target worktree, preflights path/type/untracked collisions and disk space, copies/moves through daemon-controlled staging without overwriting user changes, and atomically emits project registration/promotion lineage. Workflow ID, Chat/events, documents/issue anchor, decisions, attachments, costs and uncommitted file state remain linked; crash/retry cannot create two projects/workflows or lose source files.
5. **The inbox implements exactly ten state pills.** The canonical resolver maps daemon projections to Queued, Running, Waiting, Decision, Paused, Failed, Completed, Settled, Snoozed and Archived with stable precedence. Decision/failure/active work cannot be visually hidden merely because an item is snoozed/pinned; unknown future workflow states map honestly to a diagnostic/raw state rather than being counted as Completed.
6. **Inbox organization actions are receipted and non-destructive.** Pin/reorder, snooze/until-unsnooze, settle and archive/unarchive persist for the local principal and synchronize across surfaces. Snooze never pauses work; settle requires terminal state/no pending decisions and applies declared worktree-retention policy; archive requires settled inactive work and never deletes DCB/documents/Git history. Invalid transitions explain the required precondition.
7. **Decision badges are authoritative and distinct from unread.** Badge count derives from pending D4-5 decisions, includes severity/always-escalate priority, updates atomically on request/resolution/escalation and is not cleared by opening a workflow or marking read. Competing CLI/Desktop/Orchestrator responses converge to zero/remaining actual pending count without negative/stale badges.
8. **Unread watermarks reflect actual viewing.** The daemon stores a shared local-principal high-water sequence per workflow for user-visible event kinds. A surface advances it only after the workflow is focused/visible and the event is rendered (or via explicit mark-read), not while backgrounded/scrolled away; all surfaces converge on the shared high-water mark. Newer user-visible events increment unread, replay/time-travel does not, and pending decisions remain independently badged.
9. **Navigation is fast, filterable and accessible.** Users can filter by all ten states/project/text/decision/unread and use stable continuation pages with pinned/decision/recent ordering. Keyboard and F6 navigation reach projects/inbox/actions with visible focus, accessible state names/counts and restored selection. Cached project/workflow switch meets the <100 ms target, summary render meets the 50 ms committed-event p95 target, and large lists are virtualized without losing keyboard position.
10. **Real cross-surface/restart E2E passes.** Tests cover many projects/workflows, concurrent summaries/decision races, scratch promotion success/collision/crash/retry, all state transitions/actions, snoozed active decision, watermarks from CLI/Desktop, reconnect/replay and app/daemon restart. No source repo/scratch data is deleted unexpectedly and standard frontend/Rust/daemon checks pass.

## Dependencies

- **Prerequisite:** D5-1 shell/client; D2 project/worktree/store/cursor APIs; D4-3 workflow projections; D4-5 decisions/Task View; D3 provider summary metadata.
- **Consumers:** D1-4 CLI inbox uses these state/filter definitions; D5-3 canvas selection and D7 Mobile inbox reuse projections.
- **Related:** D6 visual design polish may refine presentation but cannot change state/action semantics without updating this contract.

## Estimated Effort

6–8 days

## Dev Notes

- Keep inbox execution state, organization metadata, pending decisions and unread as separate fields. A single overloaded status string cannot represent them correctly.
- Snooze is not pause and read is not resolved. Those distinctions need explicit tests and accessible labels.
- Promotion is a daemon transaction plus staged filesystem operation; the filesystem cannot participate in SQLite atomicity. Use a recoverable operation journal and verify content hashes before source cleanup.
- Watermark advancement should be a small receipted RPC from the focused/rendered surface. Never advance it merely because a background subscription received an event.
- Use local icons or user-selected bounded image blobs. Avoid leaking repository names/paths to third-party avatar services by default.
