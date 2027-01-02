<!--
  DecisionCard (D5-3 + D6-3): one component for Inbox rows, the right pane and
  the Reading Room. Answers go to `tamma-lawh` via `lawh.decision_answer` or
  `task.respond` (CAS on revision + answer sequence); vote counts, confirmed
  vote, agreement and locked state render strictly from daemon-confirmed data
  (never optimistic).
  Single-choice decisions commit non-destructive options (such as Accept) in
  one click while keeping an inline confirm/feedback step for destructive or
  revision choices. Multi-voter decisions (quorum > 1) keep radio selection
  plus explicit vote/lock submission.
  Always-escalate decisions need an explicit acknowledgement. For "Accept as is"
  that checkbox confirms the upfront override warning. A lost CAS race
  refreshes from the daemon and renders an honest conflict alert (role=alert).
  Pin / snooze / archive are reversible (8 s undo + history) and never touch
  the pending-decision badge.
-->
<script lang="ts">
  import { untrack } from "svelte";
  import { plainText } from "../../text-entry";
  import { DropdownMenu } from "bits-ui";
  import { announcer } from "../../a11y/announcer.svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { BlockedInstallHostEntry, BlockedInstallReason, DecisionOption, LawhDecision } from "../../ipc/types";
  import { formatInstallHost, type InstallHostScope } from "../../settings/install-hosts";
  import type { MessageKey } from "../../i18n/catalog.en";
  import { decisionDetailRows, formatDecisionHeader } from "../../lawh/document-view";
  import { escalationReason, escalationSummary, escalationText } from "../../lawh/escalation";
  import { reversible, snoozePresets, type PerformOptions, type ReversibleKind } from "../../reversible/actions.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { plainDecisionSummary, plainDecisionTitle } from "../../stores/projection";
  import { ui } from "../../stores/ui.svelte";
  import { notDoneCheckLabel, openItemText, plainNotDoneTitle } from "../../workflows/not-done";
  import { resumeEscalatedRun } from "../../workflows/resume";
  import { optionLabel } from "../../lawh/decided";
  import Icon from "../primitives/Icon.svelte";
  import ReviewThread from "../review/ReviewThread.svelte";
  import CollapsibleSummary from "./CollapsibleSummary.svelte";
  import DocumentPreview from "./DocumentPreview.svelte";
  import RepoHygieneChanges from "../settings/RepoHygieneChanges.svelte";

  let { decision, compact = false, highlighted = false }: { decision: LawhDecision; compact?: boolean; highlighted?: boolean } = $props();

  let busy = $state(false);
  let moreMenuOpen = $state(false);
  let submittingId = $state<string | null>(null);
  let draft = $state<string | null>(null);
  let pendingOption = $state<string | null>(null);
  let feedback = $state("");
  let overrideNote = $state("");
  let error = $state<string | null>(null);
  let conflict = $state<string | null>(null);
  let ack = $state(false);
  let askConflict = $state<number | null>(null);
  let answers = $state<Record<string, string>>({});
  // Prefixed so a question id such as "constructor" never reads an inherited property.
  const answerKey = (id: string): string => `q:${id}`;

  const total = $derived(decision.options.reduce((n, o) => n + o.votes, 0));
  const locked = $derived(decision.status === "decided" || decision.lockedOption !== null || decision.lawhStatus === "withdrawn");
  const isTask = $derived(decision.source === "task" || decision.id.startsWith("task-"));
  const quorum = $derived(decision.quorum ?? 1);
  const isMultiVoter = $derived(!isTask && quorum > 1);
  const selected = $derived(draft ?? decision.myVote);
  // A clarity check's questions are answered one by one; "Accept" alone has no answers to send.
  const isClarification = $derived(isTask && decision.taskKind === "clarification");
  const questions = $derived(isClarification ? (decision.questions ?? []) : []);
  let clarificationFetch = $state<{ id: string; status: "loading" | "loaded" | "failed" } | null>(null);
  const clarificationLoading = $derived(
    isClarification &&
      !locked &&
      questions.length === 0 &&
      (clarificationFetch === null || clarificationFetch.id !== decision.id || clarificationFetch.status === "loading"),
  );
  const answered = $derived(
    questions.flatMap((q) => {
      const answer = (answers[answerKey(q.id)] ?? "").trim();
      return answer ? [{ questionId: q.id, answer }] : [];
    }),
  );
  // A test command card: the suggested command in an editable field. Confirm sends the field's
  // command (edited or not); Decline is the only other choice.
  const isTestCommand = $derived(isTask && decision.taskKind === "test_command");
  const isRepoConfirm = $derived(isTask && decision.taskKind === "repo_confirm");
  const isBlockedInstallHosts = $derived(
    isTask && decision.subjectKind === "deps_install_blocked" && (decision.blockedInstallHosts?.length ?? 0) > 0,
  );
  const blockedInstallHosts = $derived<BlockedInstallHostEntry[]>(
    isBlockedInstallHosts ? (decision.blockedInstallHosts ?? []) : [],
  );
  let blockedHostSelected = $state<Record<string, boolean>>({});
  let blockedHostScope = $state<InstallHostScope>("project");
  const blockedHostKey = (h: BlockedInstallHostEntry): string => `${h.host}:${h.port}`;
  const isBlockedHostChecked = (h: BlockedInstallHostEntry): boolean => {
    if (!h.canAllow) return false;
    const key = blockedHostKey(h);
    return blockedHostSelected[key] ?? false;
  };
  const selectedAllowInstallHosts = $derived(
    blockedInstallHosts
      .filter((h) => isBlockedHostChecked(h))
      .map((h) => ({ host: h.host, port: h.port, scope: blockedHostScope })),
  );
  function blockedAllowLabel(count: number): string {
    if (count <= 1) return i18n.t("installHosts.blocked.allowRetry");
    if (count === 2) return i18n.t("installHosts.blocked.allowTwoRetry");
    if (count <= 10) return i18n.t("installHosts.blocked.allowFewRetry", { count });
    return i18n.t("installHosts.blocked.allowManyRetry", { count });
  }
  const BLOCKED_HOST_REASON_KEY: Record<BlockedInstallReason, MessageKey> = {
    host_not_allowed: "installHosts.blocked.reason.hostNotAllowed",
    port_not_allowed: "installHosts.blocked.reason.portNotAllowed",
    plain_http_not_allowed: "installHosts.blocked.reason.plainHttpNotAllowed",
    private_address: "installHosts.blocked.reason.privateAddress",
    unallowable_address: "installHosts.blocked.reason.unallowableAddress",
    tamma_port: "installHosts.blocked.reason.tammaPort",
  };
  let choosingOtherRepo = $state(false);
  let otherRepoInput = $state("");
  let rememberLocalOnly = $state(false);
  let repoConfirmNotice = $state<string | null>(null);
  let command = $state<string | null>(null);
  const commandValue = $derived(command ?? decision.testCommandCandidates?.[0] ?? "");
  // The project's lint command, offered with the test command while it has none confirmed (or,
  // once the test command is confirmed, on its own: `lintOnly`). Confirm sends it as shown or
  // edited; cleared, the offer is declined.
  let lintCommand = $state<string | null>(null);
  const lintOnly = $derived(isTestCommand && decision.lintOnly === true);
  const lintOffered = $derived((decision.lintCommandCandidates?.length ?? 0) > 0);
  const lintValue = $derived(lintCommand ?? decision.lintCommandCandidates?.[0] ?? "");
  // What Confirm needs: the test command, or on a lint-only card the lint command.
  const confirmValue = $derived(lintOnly ? lintValue : commandValue);
  // Its commands load from the task inbox after the card arrives: until then (and unless that
  // failed) nothing can be answered, so "none found" never shows before the files were read.
  // A card without its workflow cannot load them: the person types one.
  const testCommandFailed = $derived(
    isTestCommand && decision.testCommandCandidates === undefined && (decision.testCommandLoadFailed === true || !decision.workflowId),
  );
  const testCommandLoading = $derived(isTestCommand && !locked && decision.testCommandCandidates === undefined && !testCommandFailed);
  const visibleOptions = $derived(
    isRepoConfirm || isBlockedInstallHosts
      ? []
      : isTestCommand
        ? decision.options.filter((o) => o.id === "reject")
        : clarificationLoading
          ? []
          : isClarification
            ? decision.options.filter((o) => o.id !== "accept")
            : decision.options,
  );
  const needsFeedback = $derived(isTask && (isMultiVoter ? selected === "request_revision" : pendingOption === "request_revision"));
  const project = $derived(daemon.state.projects.find((p) => p.id === decision.projectId)?.name ?? decision.projectId);
  const reviewKind = $derived(decision.documentType === "plan" ? "plan" : "diff");
  const headerLabel = $derived(formatDecisionHeader(decision, project));
  const displayTitle = $derived(plainDecisionTitle(decision.title, decision));
  const escalation = $derived(decision.escalation);
  const displaySummary = $derived(escalation ? escalationSummary(decision.summary, escalation) : plainDecisionSummary(decision.summary, decision));
  const reason = $derived.by(() => {
    if (!escalation) return "";
    const text = escalationReason(escalation);
    return decision.notDoneChecks ? plainNotDoneTitle(text, decision.notDoneChecks) : text;
  });
  const question = $derived(escalation?.question ? escalationText(escalation.question) : "");
  const replying = $derived(Boolean(escalation?.question) && pendingOption === "request_revision");
  let showHygiene = $state(false);
  const rawVerdict = $derived(typeof decision.documentBody?.["verdict"] === "string" ? decision.documentBody["verdict"].trim().toLowerCase() : "");
  const verdict = $derived(rawVerdict.replaceAll("_", " "));
  const isRequestChangesReview = $derived(rawVerdict === "request_changes");
  const reviewIssueCount = $derived(Array.isArray(decision.documentBody?.["issues"]) ? decision.documentBody["issues"].length : 0);
  const hasRecommendedNonAccept = $derived(decision.options.some((o) => o.id !== "accept" && o.recommended === true));
  const acceptOption = $derived(decision.options.find((o) => o.id === "accept") ?? null);
  const offersOverride = $derived(
    Boolean(!isMultiVoter && decision.notDone && acceptOption && (decision.notDoneAcceptAsIs || acceptOption.label === "Accept as is")),
  );
  const overrideWarningId = $props.id();
  const UNRESOLVED_ESCALATION_CODES = new Set([
    "ReviewUndecidable",
    "RoundsExhausted",
    "ValidationExhausted",
    "BudgetExhausted",
    "AmbiguityAboveThreshold",
  ]);
  const escalationDisallowsAcceptPrimary = $derived(
    Boolean(decision.escalated || decision.taskKind === "escalation" || escalation) &&
      !decision.notDone &&
      (hasRecommendedNonAccept ||
        acceptOption?.recommended === false ||
        (escalation?.reasonCode !== null && escalation?.reasonCode !== undefined && UNRESOLVED_ESCALATION_CODES.has(escalation.reasonCode)) ||
        (escalation?.issues.length ?? 0) > 0 ||
        /\brequest a revision or reject\b/i.test(`${decision.summary} ${displaySummary}`)),
  );
  // A run that is not done lists its open work by name; it never shows the question's or run's ids.
  const notDoneOpen = $derived(decision.notDone ? (decision.notDoneOpen ?? []) : []);
  const detailRows = $derived(decision.notDone ? [] : decisionDetailRows(decision));
  const technicalDetails = $derived(escalation?.technicalDetails ?? []);
  const leading = $derived(decision.options.reduce((m, o) => Math.max(m, o.votes), 0));
  const selectedOption = $derived(decision.options.find((o) => o.id === selected) ?? null);
  const pendingChoice = $derived(decision.options.find((o) => o.id === pendingOption) ?? null);
  const requiresAck = $derived(!isBlockedInstallHosts && (decision.severity === "always_escalate" || offersOverride));
  const ackSatisfied = $derived(!requiresAck || ack);
  const clarifyFieldPrefix = `${overrideWarningId}-clarify`;
  function optionRequiresAck(o: DecisionOption): boolean {
    if (!requiresAck) return false;
    // Only explicit safe non-approving choices (Reject, Escalate, and clarification "Reply in
    // your own words") bypass the acknowledgement box; destructive choices (delete, discard,
    // abort, etc.) and approvals still require explicit acknowledgement.
    const id = o.id.toLowerCase();
    if (id === "reject" || id === "escalate") return false;
    if (isClarification && id === "request_revision") return false;
    return true;
  }
  const blockedByCliDaemon = $derived(decision.taskKind === "governance_change" && daemon.needsDesktopRestart);
  const willSettle = $derived(
    isTask ? true : quorum <= 1 || (selectedOption !== null && selectedOption.votes + (selected === decision.myVote ? 0 : 1) >= quorum),
  );
  const canSubmit = $derived(
    !locked &&
      !blockedByCliDaemon &&
      selected !== null &&
      (!selectedOption || !optionRequiresAck(selectedOption) || ack) &&
      (!needsFeedback || feedback.trim().length > 0) &&
      !busy &&
      !(decision.myVote !== null && selected === decision.myVote),
  );
  const canConfirmPending = $derived(
    !locked &&
      !blockedByCliDaemon &&
      pendingChoice !== null &&
      (!optionRequiresAck(pendingChoice) || ack) &&
      (!needsFeedback || decision.notDone || feedback.trim().length > 0) &&
      !busy,
  );
  const flags = $derived(reversible.flagsOf(decision.id));
  const snoozed = $derived(reversible.isSnoozed(decision.id));

  function isDestructiveOption(o: DecisionOption): boolean {
    return /^(reject|deny|cancel|abort|delete|discard)/i.test(o.id) || /^reject\b/i.test(o.label.trim());
  }

  function needsTwoStep(o: DecisionOption): boolean {
    if (o.id === "accept" && isRequestChangesReview) return true;
    return o.id === "request_revision" || isDestructiveOption(o);
  }

  function isPrimaryOption(o: DecisionOption): boolean {
    if (isRequestChangesReview) return o.id === "request_revision";
    if (o.id === "accept" && (offersOverride || escalationDisallowsAcceptPrimary)) return false;
    if (decision.notDone && o.recommended && !isDestructiveOption(o)) return true;
    return !needsTwoStep(o) && (o.recommended || (o.id === "accept" && !hasRecommendedNonAccept));
  }

  // Inbox refreshes replace the object. Only a different decision or revision needs fresh consent.
  const decisionVersion = $derived(`${decision.id}:${decision.taskRevision ?? decision.revision}`);
  const blockedInstallSitesKey = $derived(
    `${decision.id}:${decision.taskRevision ?? decision.revision}:${blockedInstallHosts
      .map((h) => `${h.host}:${h.port}:${h.reason}:${h.canAllow ? 1 : 0}`)
      .join(",")}`,
  );
  const blockedInstallDefaultScope = $derived<InstallHostScope>(
    decision.blockedInstallDefaultScope ?? "project",
  );
  $effect(() => {
    void decisionVersion;
    ack = false;
    overrideNote = "";
    blockedHostScope = untrack(() => blockedInstallDefaultScope);
  });
  $effect(() => {
    void blockedInstallSitesKey;
    blockedHostSelected = {};
  });

  let lastClarificationFetchId: string | null = null;
  let lastClarificationFetchLive: typeof daemon.state.live = null;
  $effect(() => {
    if (!isClarification || locked || questions.length > 0) return;
    const id = decision.id;
    const phase = daemon.connection.phase;
    const live = daemon.state.live;
    const liveState = live?.state ?? null;
    if (phase === "connecting") return;
    if (phase !== "connected" || (liveState !== null && liveState !== "connected")) {
      if (lastClarificationFetchId === id) {
        lastClarificationFetchId = null;
        lastClarificationFetchLive = null;
      }
      clarificationFetch = { id, status: "failed" };
      return;
    }
    if (lastClarificationFetchId === id && lastClarificationFetchLive === live) return;
    lastClarificationFetchId = id;
    lastClarificationFetchLive = live;
    clarificationFetch = { id, status: "loading" };
    let cancelled = false;
    let settled = false;
    void daemon
      .refreshTasks(decision.workflowId ? { state: "pending", workflowId: decision.workflowId } : { state: "pending" })
      .then(() => {
        settled = true;
        if (!cancelled) {
          clarificationFetch = { id, status: "loaded" };
        }
      })
      .catch(() => {
        settled = true;
        if (!cancelled) {
          clarificationFetch = { id, status: "failed" };
        }
      });
    return () => {
      cancelled = true;
      if (!settled && lastClarificationFetchId === id) {
        lastClarificationFetchId = null;
        lastClarificationFetchLive = null;
      }
    };
  });

  $effect(() => {
    // A replaced or newly locked decision should never carry over an open menu.
    void decision.id;
    void locked;
    moreMenuOpen = false;
  });

  function closeMoreMenuOnEscape(event: KeyboardEvent): void {
    if (event.key !== "Escape" || !moreMenuOpen || event.defaultPrevented) return;
    // Bits UI handles Escape on the document first. The fallback only closes this menu
    // when no modal is open, including when WebKit sends the event outside the portal.
    if (document.querySelector(':is([role="dialog"], [role="alertdialog"])[aria-modal="true"]:not([hidden]):not([data-state="closed"])')) return;
    event.preventDefault();
    moreMenuOpen = false;
  }

  $effect(() => {
    if (!moreMenuOpen) return;
    window.addEventListener("keydown", closeMoreMenuOnEscape);
    return () => window.removeEventListener("keydown", closeMoreMenuOnEscape);
  });

  $effect(() => {
    if (locked) {
      error = null;
      // The conflict refresh can lock the card with someone else's answer.
      if (!offersOverride) conflict = null;
      draft = null;
      pendingOption = null;
      feedback = "";
      answers = {};
      command = null;
      lintCommand = null;
    }
  });

  function choose(optionId: string): void {
    if (locked || busy || blockedByCliDaemon) return;
    draft = optionId;
    error = null;
    conflict = null;
  }

  function clickSingleOption(option: DecisionOption): void {
    if (locked || busy || (optionRequiresAck(option) && !ack) || blockedByCliDaemon) return;
    error = null;
    conflict = null;
    if (needsTwoStep(option)) {
      if (pendingOption === option.id) {
        pendingOption = null;
        feedback = "";
      } else {
        pendingOption = option.id;
        feedback = "";
      }
      return;
    }
    pendingOption = null;
    feedback = "";
    void submit(option.id);
  }

  async function submitBlockedInstallHosts(
    response: "accept" | "reject",
    extra: {
      allowInstallHosts?: { host: string; port?: number; scope?: InstallHostScope }[];
      runUnconfined?: boolean;
    } = {},
  ): Promise<void> {
    if (busy || locked) return;
    busy = true;
    submittingId = response;
    error = null;
    try {
      const r = await daemon.answerDecision(decision.id, response, extra);
      if (r.state !== "committed") {
        error = r.reason?.trim() || i18n.t("decision.notRecorded", { state: r.state });
      }
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
      submittingId = null;
    }
  }

  async function submitRepoConfirm(
    response: "accept" | "reject",
    extra: { repoChoice?: "confirm" | "other" | "local_only"; repo?: string; rememberLocalOnly?: boolean } = {},
  ): Promise<void> {
    if (busy || locked) return;
    busy = true;
    submittingId = response;
    error = null;
    repoConfirmNotice = null;
    try {
      const r = await daemon.answerDecision(decision.id, response, extra);
      if (r.notice?.trim()) {
        repoConfirmNotice = r.notice.trim();
      }
      if (r.state !== "committed") {
        error = r.reason?.trim() || i18n.t("decision.notRecorded", { state: r.state });
      }
      choosingOtherRepo = false;
      otherRepoInput = "";
      rememberLocalOnly = false;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
      submittingId = null;
    }
  }

  async function submit(optionId: string): Promise<void> {
    busy = true;
    submittingId = optionId;
    error = null;
    conflict = null;
    try {
      const isNotDoneOverride = optionId === "accept" && offersOverride;
      const trimmedFeedback = isNotDoneOverride ? overrideNote.trim() : feedback.trim();
      const soleClarificationReply =
        isClarification &&
        decision.subjectKind === "requirements" &&
        optionId === "request_revision" &&
        questions.length === 1 &&
        trimmedFeedback.length > 0;
      const effectiveOptionId = soleClarificationReply ? "accept" : optionId;
      const notes = soleClarificationReply
        ? ""
        : isTestCommand && optionId === "accept"
          ? lintOnly
            ? ""
            : commandValue.trim()
          : optionId === "request_revision" || optionId === "escalate" || isNotDoneOverride
            ? trimmedFeedback
            : "";
      const withAnswers = soleClarificationReply
        ? { answers: [{ questionId: questions[0]!.id, answer: trimmedFeedback }] }
        : optionId === "accept" && answered.length
          ? { answers: answered }
          : {};
      const lint = isTestCommand && optionId === "accept" && lintOffered ? lintValue.trim() : undefined;
      const r = decision.escalated
        ? await resumeEscalatedRun({ kind: "local", decisionId: decision.id, optionId: effectiveOptionId, ...(notes ? { notes } : {}), ...withAnswers })
        : await daemon.answerDecision(decision.id, effectiveOptionId, { ...(notes ? { notes } : {}), ...withAnswers, ...(lint !== undefined ? { lintCommand: lint } : {}) });
      if (isNotDoneOverride && r.state === "committed" && r.settled === false) {
        error = i18n.t("decision.notRecorded", { state: i18n.t("decision.pending") });
      } else if (r.state === "committed") {
        draft = null;
        pendingOption = null;
        feedback = "";
        overrideNote = "";
        answers = {};
        command = null;
        lintCommand = null;
        if (r.settled) {
          announcer.announce("decision", { title: displayTitle, state: i18n.t("decision.locked") });
        }
      } else if (r.state === "conflict") {
        draft = null;
        pendingOption = null;
        const by = decision.decidedBy;
        conflict = by
          ? i18n.t("decision.conflictBy", { who: by.who, surface: by.surface, time: i18n.time(by.at) })
          : i18n.t("decision.conflict");
        announcer.announce("error", { message: conflict });
      } else {
        error =
          r.code === "TEST_COMMAND.LINT_INVALID"
            ? i18n.t("decision.testCommandLintInvalid")
            : (r.reason?.trim() || i18n.t("decision.notRecorded", { state: r.state }));
      }
    } catch (e) {
      const message = e instanceof Error ? e.message : String(e);
      error = message.trim() || i18n.t("decision.notRecorded", { state: "unknown" });
    } finally {
      busy = false;
      submittingId = null;
    }
  }

  function act(kind: ReversibleKind, opts: PerformOptions = {}): void {
    const r = reversible.perform(kind, decision.id, displayTitle, opts);
    if (!r.ok && r.reason === "conflict_pinned") askConflict = opts.until ?? null;
    else askConflict = null;
  }
</script>

<article
  class="card p-4 text-xs {highlighted ? 'ring-2 ring-accent' : ''} {decision.severity === 'always_escalate' && !locked ? 'border-danger/50' : ''}"
  aria-labelledby="decision-title-{decision.id}"
  data-testid="decision-{decision.id}"
>
  <div class="flex flex-wrap items-center gap-1.5">
    {#if locked}
      <span class="chip border-ok/40 bg-ok/10 text-ok"><Icon name="lock" size={11} />{i18n.t("decision.locked")}</span>
    {:else if decision.escalated}
      <span class="chip border-warn/40 bg-warn/10 text-warn" data-testid="decision-needs-you"><Icon name="flag" size={11} />{i18n.t("decision.needsYou")}</span>
    {:else}
      <span class="chip border-warn/40 bg-warn/10 text-warn" data-testid="decision-required"><Icon name="flag" size={11} />{i18n.t("decision.pending")}</span>
    {/if}
    {#if decision.severity === "always_escalate"}
      <span class="chip border-danger/40 bg-danger/10 text-danger"><Icon name="alert" size={11} />{i18n.t("decision.alwaysEscalate")}</span>
    {/if}
    {#if flags.pinned}<span class="chip text-accent-2" data-testid="pinned-chip"><Icon name="target" size={11} />{i18n.t("decision.pinned")}</span>{/if}
    {#if snoozed && flags.snoozedUntil}<span class="chip text-muted" data-testid="snoozed-chip"><Icon name="clock" size={11} />{i18n.t("decision.snoozedUntil", { time: i18n.time(flags.snoozedUntil) })}</span>{/if}
    <span class="ms-auto truncate text-muted" data-testid="decision-header-meta">{headerLabel}</span>
    <DropdownMenu.Root bind:open={moreMenuOpen}>
      <DropdownMenu.Trigger type="button" aria-expanded={moreMenuOpen} class="icon-btn !size-6" aria-label={i18n.t("decision.more", { title: displayTitle })}><Icon name="chevronDown" size={13} /></DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content class="z-50 min-w-48 pop-surface p-1 text-xs" align="end" preventScroll={false}>
          <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" onSelect={() => act(flags.pinned ? "unpin" : "pin")}>
            <Icon name="target" size={13} />{i18n.t(flags.pinned ? "action.unpin" : "action.pin")}
          </DropdownMenu.Item>
          {#if snoozed}
            <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" onSelect={() => act("unsnooze")}><Icon name="clock" size={13} />{i18n.t("action.unsnooze")}</DropdownMenu.Item>
          {:else}
            {#each snoozePresets(Date.now()) as p (p.id)}
              <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" onSelect={() => act("snooze", { until: p.until })}>
                <Icon name="clock" size={13} />{i18n.t(`snooze.${p.id}`)}<span class="ms-auto font-mono text-faint">{i18n.time(p.until)}</span>
              </DropdownMenu.Item>
            {/each}
          {/if}
          <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" onSelect={() => act(flags.archived ? "unarchive" : "archive")}>
            <Icon name="inbox" size={13} />{i18n.t(flags.archived ? "action.unarchive" : "action.archive")}
          </DropdownMenu.Item>
          <DropdownMenu.Separator class="my-1 h-px bg-line" />
          <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" onSelect={() => ui.openView("lineage")}><Icon name="layers" size={13} />{i18n.t("decision.lineage")}</DropdownMenu.Item>
          <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" onSelect={() => (reversible.historyOpen = true)}><Icon name="rotateCcw" size={13} />{i18n.t("history.title")}</DropdownMenu.Item>
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  </div>
  <div class="mt-2 flex flex-wrap items-center gap-2">
    <h3 id="decision-title-{decision.id}" class="text-sm leading-snug font-semibold">{displayTitle}</h3>
    {#if verdict}<span class="chip text-muted" data-testid="decision-verdict">{verdict}</span>{/if}
  </div>
  {#if decision.context}<p class="mt-1 text-2xs text-muted" data-testid="decision-context"><Icon name="info" size={11} class="me-1 inline" />{decision.context}</p>{/if}
  {#if decision.command}
    <pre class="mt-2 max-h-48 overflow-auto rounded-md border border-line bg-surface-2 px-2.5 py-2 font-mono text-xs whitespace-pre-wrap break-all text-fg select-text" dir="ltr" data-testid="decision-command"><code>{decision.command}</code></pre>
    {#if decision.commandTruncated && decision.commandTruncated > 0}
      <p class="mt-1 text-2xs text-muted" data-testid="decision-command-truncated">{i18n.t("decision.commandTruncated", { count: decision.commandTruncated })}</p>
    {/if}
  {/if}
  {#if escalation}
    {#if displaySummary}<p class="mt-1 whitespace-pre-wrap break-words text-muted" data-testid="decision-escalation-summary">{displaySummary}</p>{/if}
    {#if reason && reason !== displaySummary && reason !== displayTitle}<p class="mt-1 whitespace-pre-wrap break-words text-muted" data-testid="decision-escalation-reason">{reason}</p>{/if}
    {#if escalation.designBudget}
      <p class="mt-1 text-muted" data-testid="decision-design-budget">
        {i18n.t(escalation.designBudget === "used_up" ? "designBudget.card.usedUp" : "designBudget.card.none")}
        <button type="button" class="underline hover:text-fg" data-testid="decision-design-budget-link" onclick={() => ui.openDesignBudget(decision.projectId)}>{i18n.t("designBudget.card.link")}</button>
      </p>
    {/if}
    {#if question && displaySummary !== question}
      <p class="mt-1 whitespace-pre-wrap break-words font-medium">{question}</p>
    {/if}
    {#if escalation.designCreate}
      {@const create = escalation.designCreate}
      <!-- What Allow sends, in the designer's words, apart from Tamma's question. -->
      <figure class="mt-2" data-testid="decision-design-prompt">
        <figcaption class="text-muted">{i18n.t("designBudget.card.prompt")}</figcaption>
        <blockquote class="mt-1 whitespace-pre-wrap break-words border-s-2 border-border ps-2 text-muted" dir="auto" data-testid="decision-design-prompt-text">{create.prompt}</blockquote>
        <p class="mt-1 text-muted" data-testid="decision-design-count">{i18n.t("designBudget.card.count", { count: create.count })}</p>
        {#if create.images.length}
          <p class="mt-1 text-muted">{i18n.t("designBudget.card.images")}</p>
          <ul class="ps-4 list-disc text-muted" data-testid="decision-design-images">
            <!-- By position: Allow sends a repeated link as given, so it is listed each time. -->
            {#each create.images as link, i (i)}
              <li class="break-all" dir="ltr">{link}</li>
            {/each}
          </ul>
        {/if}
        {#if create.model}<p class="mt-1 text-muted" data-testid="decision-design-model">{i18n.t("designBudget.card.model", { model: create.model })}</p>{/if}
        {#if create.referenceIds.length}<p class="mt-1 break-all text-muted" data-testid="decision-design-references">{i18n.t("designBudget.card.references", { ids: create.referenceIds.join(", ") })}</p>{/if}
      </figure>
    {/if}
    {#if escalation.issues.length}
      <h4 class="mt-2 font-semibold">{i18n.t("decision.escalation.openIssues")}</h4>
      <ul class="mt-1 list-disc space-y-1 ps-4 text-muted" data-testid="decision-escalation-issues">
        {#each escalation.issues as issue (issue)}
          <li class="whitespace-pre-wrap break-words">{escalationText(issue)}</li>
        {/each}
      </ul>
    {/if}
    {#if escalation.reviewKind && decision.workflowId && decision.documentType !== "plan" && decision.documentType !== "review"}
      <ReviewThread workflowId={decision.workflowId} kind={escalation.reviewKind}
        version={daemon.reviewVersion(decision.projectId, decision.workflowId, escalation.reviewKind)}
        documentId={escalation.reviewId ?? decision.documentId} />
    {/if}
  {:else if displaySummary && (!compact || isTask)}
    <CollapsibleSummary text={displaySummary} class="mt-1 text-muted" />
  {/if}
  {#if decision.repoHygiene && decision.workflowId}
    <button type="button" class="btn btn-sm mt-2" data-testid="repo-hygiene-show" onclick={() => (showHygiene = !showHygiene)}>{i18n.t(showHygiene ? "hygiene.hideChanges" : "hygiene.showChanges")}</button>
    {#if showHygiene}<RepoHygieneChanges workflowId={decision.workflowId} />{/if}
  {/if}
  {#if decision.commitPushHooks}
    <div class="mt-2 text-xs text-muted" data-testid="commit-push-hooks">
      <p>{i18n.t("commitPush.hooksNote")}</p>
      {#if decision.hookCommands?.length}
        <p class="mt-1">{i18n.t("commitPush.hookCommands")}</p>
        <ul class="mt-1 list-disc ps-4" data-testid="commit-push-hook-commands">
          {#each decision.hookCommands as cmd, i (i)}
            <li><code dir="ltr">{cmd.command}</code> <span class="chip text-muted">{i18n.t("commitPush.hookLevel", { level: cmd.level })}</span></li>
          {/each}
        </ul>
      {/if}
      {#if decision.hookOpaque}
        <p class="mt-1" data-testid="commit-push-hook-opaque">{i18n.t("commitPush.hookOpaque", { count: decision.hookOpaque })}</p>
      {/if}
      {#if decision.hookFiles?.length}
        <p class="mt-1">{i18n.t("commitPush.hookFilesChanged")}</p>
        <ul class="mt-1 list-disc ps-4" data-testid="commit-push-hook-files">
          {#each decision.hookFiles as file (file)}
            <li><code dir="ltr">{file}</code></li>
          {/each}
        </ul>
      {/if}
    </div>
  {:else if decision.commitPush}<p class="mt-2 text-xs text-muted" data-testid="commit-push-note">{i18n.t(decision.commitPushOnly ? "commitPush.approvePushNote" : "commitPush.approveNote")}</p>{/if}
  {#if decision.documentBody || decision.documentId}
    {#if decision.workflowId && (decision.documentType === "plan" || decision.documentType === "review")}
      <ReviewThread workflowId={decision.workflowId} kind={reviewKind}
        version={daemon.reviewVersion(decision.projectId, decision.workflowId, reviewKind)}
        documentId={decision.documentId} />
    {/if}
    <DocumentPreview {decision} hideVerdict={!!verdict} projectName={project} maxHeight={compact ? "14rem" : "22rem"} />
  {/if}

  {#if askConflict !== null}
    <div class="mt-2 flex flex-wrap items-center gap-2 rounded-lg border border-warn/40 bg-warn/10 px-2.5 py-2" data-testid="pin-snooze-conflict">
      <span class="flex-1">{i18n.t("reversible.conflict")}</span>
      <button type="button" class="btn btn-sm" onclick={() => act("snooze", { until: askConflict ?? undefined, resolution: "snooze_wins" })}>{i18n.t("reversible.snoozeWins")}</button>
      <button type="button" class="btn btn-sm" onclick={() => (askConflict = null)}>{i18n.t("reversible.pinWins")}</button>
    </div>
  {/if}

  {#if notDoneOpen.length > 0}
    <details open class="mt-2.5 text-2xs text-muted" data-testid="decision-details">
      <summary class="cursor-pointer select-none hover:text-fg" aria-label={i18n.t("decision.details")} data-testid="decision-details-toggle">{i18n.t("decision.details")}</summary>
      <div class="mt-1.5 rounded-md border border-line bg-surface-2 px-2.5 py-1.5 text-xs" data-testid="decision-not-done-open">
        <p class="font-semibold text-fg">{i18n.t("notDone.openHeading")}</p>
        {#each notDoneOpen as work (work.check)}
          <div class="mt-1.5" data-testid="decision-not-done-check" data-check={work.check}>
            <p class="text-fg">{notDoneCheckLabel(work.check)}</p>
            {#if work.items.length > 0}
              <ul class="mt-0.5 list-disc space-y-0.5 ps-4 text-muted">
                {#each work.items as item, i (i)}
                  <li class="whitespace-pre-wrap break-words select-text">{openItemText(item)}</li>
                {/each}
              </ul>
            {/if}
          </div>
        {/each}
      </div>
    </details>
  {:else if detailRows.length > 0 || technicalDetails.length > 0}
    <details class="mt-2.5 text-2xs text-muted" data-testid="decision-details">
      <summary class="cursor-pointer select-none hover:text-fg" aria-label={i18n.t("decision.details")} data-testid="decision-details-toggle">{i18n.t("decision.details")}</summary>
      {#if detailRows.length > 0}
        <dl class="mt-1.5 grid grid-cols-[auto_1fr] gap-x-3 gap-y-0.5 rounded-md border border-line bg-surface-2 px-2.5 py-1.5 font-mono text-2xs">
          {#each detailRows as row (row.label)}
            <dt class="text-faint">{row.label}</dt>
            <dd class="truncate text-fg select-text" title={row.value}>{row.value}</dd>
          {/each}
        </dl>
      {/if}
      {#if technicalDetails.length > 0}
        <div class="mt-1.5 rounded-md border border-line bg-surface-2 px-2.5 py-1.5 font-mono text-2xs" data-testid="decision-technical-details">
          <p class="font-semibold text-fg">{i18n.t("decision.escalation.technicalDetails")}</p>
          <ul class="mt-1 list-disc space-y-1 ps-4 text-muted">
            {#each technicalDetails as diag (diag)}
              <li class="whitespace-pre-wrap break-words select-text">{diag}</li>
            {/each}
          </ul>
        </div>
      {/if}
    </details>
  {/if}

  {#snippet responseAlerts()}
    {#if conflict}<p class="mt-2 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-danger" role="alert" data-testid="decision-conflict">{conflict}</p>{/if}
    {#if !locked && error}<p class="mt-2 text-danger" role="alert" data-testid="decision-error">{error}</p>{/if}
  {/snippet}
  {#if locked || !offersOverride}{@render responseAlerts()}{/if}

  {#if isMultiVoter}
    <div class="mt-3" data-testid="agreement">
      <div class="flex justify-between text-2xs text-muted"><span>{i18n.t("decision.agreement")}</span><span class="font-mono tabular-nums">{i18n.t("decision.agreementCount", { count: Math.min(leading, quorum), quorum })}</span></div>
      <div class="mt-1 h-1 overflow-hidden rounded-full bg-raised" role="meter" aria-valuemin={0} aria-valuemax={quorum} aria-valuenow={Math.min(leading, quorum)} aria-label={i18n.t("decision.agreement")}>
        <div class="h-full bg-accent" style:width="{(Math.min(leading, quorum) / quorum) * 100}%"></div>
      </div>
    </div>

    {#if decision.options.length}
      <div class="mt-3 flex flex-col gap-1.5" role="radiogroup" aria-label={i18n.t("decision.options", { title: displayTitle })}>
        {#each decision.options as o (o.id)}
          {@const share = total === 0 ? 0 : Math.round((o.votes / total) * 100)}
          {@const picked = selected === o.id}
          {@const confirmedVote = decision.myVote === o.id}
          {@const final = decision.lockedOption === o.id}
          <button
            type="button"
            role="radio"
            aria-checked={picked}
            aria-label={i18n.t("decision.vote", { label: o.label })}
            disabled={locked || busy}
            class="relative overflow-hidden rounded-lg border px-3 py-2 text-start transition-colors {final ? 'border-ok bg-ok/5' : picked ? 'border-accent' : 'border-line hover:border-border'} disabled:cursor-default"
            onclick={() => choose(o.id)}
          >
            <span class="absolute inset-y-0 start-0 bg-accent/10" style:width="{share}%" aria-hidden="true"></span>
            <span class="relative flex items-center gap-2">
              <Icon name={final ? "lock" : picked ? "checkCircle" : "circleDashed"} size={14} class={final ? "text-ok" : picked ? "text-accent" : "text-faint"} />
              <span class="min-w-0 flex-1">
                <span class="font-medium">{o.label}</span>
                {#if o.recommended}<span class="ms-1 text-2xs text-accent">{i18n.t("decision.recommended")}</span>{/if}
                {#if confirmedVote && !final}<span class="ms-1 text-2xs text-ok" data-testid="confirmed-vote">{i18n.t("decision.yourVote")}</span>{/if}
                {#if o.detail && !compact}<span class="block text-2xs text-muted">{o.detail}</span>{/if}
              </span>
              <span class="font-mono text-muted tabular-nums">{o.votes}</span>
            </span>
          </button>
        {/each}
      </div>
    {/if}

    {#if locked && decision.decidedBy}
      <p class="mt-2 text-2xs text-muted" data-testid="decided-by">{i18n.t("decision.decidedBy", { who: decision.decidedBy.who, surface: decision.decidedBy.surface, time: i18n.time(decision.decidedBy.at) })}</p>
    {/if}

    {#if !locked && decision.options.length}
      <footer class="sticky bottom-0 z-10 -mx-4 mt-3 border-t border-line bg-surface px-4 py-2">
        {#if decision.severity === "always_escalate"}
          <label class="mt-3 flex items-start gap-2 text-2xs text-muted">
            <input type="checkbox" class="mt-0.5 accent-[var(--color-danger)]" bind:checked={ack} />
            {i18n.t("decision.ack")}
          </label>
        {/if}
        <div class="mt-3 flex items-center gap-2">
          <span class="text-2xs text-muted">
            {#if decision.myVote && selected === decision.myVote}
              {i18n.t("decision.voteRecorded")}
            {:else if selected}
              {i18n.t("decision.confirmToRecord")}
            {:else}
              {i18n.t("decision.voteThenLock")}
            {/if}
          </span>
          <button type="button" class="btn btn-sm btn-primary ms-auto" disabled={!canSubmit} onclick={() => selected && void submit(selected)} data-testid="decision-submit">
            <Icon name={willSettle ? "lock" : "checkCircle"} size={13} />{busy ? i18n.t("decision.recording") : willSettle ? i18n.t("decision.lock") : i18n.t("decision.submitVote")}
          </button>
        </div>
      </footer>
    {/if}
  {:else if decision.options.length}
    {#if locked}
      <div class="mt-3 flex flex-col gap-1.5">
        {#each decision.options as o (o.id)}
          {@const final = decision.lockedOption === o.id}
          <div class="flex items-center gap-2 rounded-lg border px-3 py-2 {final ? 'border-ok bg-ok/5' : 'border-line opacity-60'}" data-testid={final ? "decision-locked-option" : undefined}>
            <Icon name={final ? "lock" : "circleDashed"} size={14} class={final ? "text-ok" : "text-faint"} />
            <span class="min-w-0 flex-1">
              <span class="font-medium">{optionLabel(decision, o)}</span>
              {#if o.detail && !compact}<span class="block text-2xs text-muted">{o.detail}</span>{/if}
            </span>
          </div>
        {/each}
      </div>
      {#if decision.answerNote}
        <div class="mt-2 rounded-lg border border-line px-3 py-2" data-testid="decision-answer-note">
          <p class="text-2xs text-muted">{i18n.t("decision.yourReply")}</p>
          <p class="mt-0.5 whitespace-pre-wrap">{decision.answerNote}</p>
        </div>
      {/if}
      {#if decision.decidedBy}
        <p class="mt-2 text-2xs text-muted" data-testid="decided-by">{i18n.t("decision.decidedBy", { who: decision.decidedBy.who, surface: decision.decidedBy.surface, time: i18n.time(decision.decidedBy.at) })}</p>
      {/if}
    {:else}
      <!-- A clarification or blocked-host list can fill the pane. Pinning its fields to the bottom covers the heading and badges. -->
      <footer class="-mx-4 mt-3 border-t border-line bg-surface px-4 py-2 {isClarification || isBlockedInstallHosts ? '' : 'sticky bottom-0 z-10'}">
        {#if blockedByCliDaemon}
          <div
            class="mb-2 flex flex-wrap items-center gap-2 rounded-lg border border-warn/40 bg-warn/10 px-2.5 py-2 text-xs text-fg"
            role="alert"
            data-testid="governance-restart-notice"
          >
            <span class="min-w-0 flex-1">
              Tamma was started from the command line, so settings can't be changed here. Restart Tamma to manage settings.
            </span>
            <button
              type="button"
              class="btn btn-sm btn-primary"
              disabled={daemon.restartingDaemon}
              data-testid="decision-restart-tamma"
              onclick={() => void daemon.restartOwnedDaemon(false)}
            >
              {daemon.restartingDaemon ? "Restarting…" : "Restart Tamma"}
            </button>
          </div>
        {/if}
        {#if offersOverride}
          <!-- The checkbox confirms the warning. Accept as is sends the answer without
               growing the chat row to reveal another confirmation below the buttons. -->
          <p class="text-xs text-warn" id={overrideWarningId} data-testid="decision-not-done-override-warning">
            {i18n.t("decision.notDoneAcceptAsIsWarning")}
          </p>
          <label class="mt-2 flex flex-col gap-1 text-2xs text-muted">
            <span>{i18n.t("decision.notDoneAcceptAsIsNoteLabel")}</span>
            <textarea {...plainText}
              rows="1"
              class="field h-auto w-full resize-y py-1.5 text-xs"
              placeholder={i18n.t("decision.notDoneAcceptAsIsNotePlaceholder")}
              bind:value={overrideNote}
              disabled={busy}
            ></textarea>
          </label>
        {/if}
        {#if requiresAck}
          <label class="mt-3 flex items-start gap-2 text-2xs text-muted">
            <input
              type="checkbox"
              class="mt-0.5 accent-[var(--color-danger)]"
              bind:checked={ack}
              disabled={busy || blockedByCliDaemon}
              aria-describedby={offersOverride ? overrideWarningId : undefined}
            />
            {i18n.t("decision.ack")}
          </label>
        {/if}
        {#if clarificationLoading}
          <p class="mb-2 flex items-center gap-2 text-xs text-muted" role="status" aria-live="polite" data-testid="clarification-loading">
            <Icon name="clock" size={13} class="shrink-0 text-faint" />
            {i18n.t("decision.clarifyLoading")}
          </p>
        {:else if questions.length}
          <form
            class="mb-2.5 flex flex-col gap-2"
            data-testid="clarification-answers"
            onsubmit={(e) => {
              e.preventDefault();
              if (answered.length) void submit("accept");
            }}
          >
            <p class="text-2xs text-muted">{i18n.t("decision.clarifyIntro")}</p>
            {#each questions as q (q.id)}
              <label for="{clarifyFieldPrefix}-{q.id}" class="flex flex-col gap-1 text-2xs text-muted">
                <span class="text-xs text-fg" aria-hidden="true">{q.text}</span>
                <textarea {...plainText}
                  id="{clarifyFieldPrefix}-{q.id}"
                  aria-label={q.text}
                  rows="2"
                  class="field h-auto w-full resize-y py-1.5 text-xs"
                  placeholder={i18n.t("decision.clarifyPlaceholder")}
                  bind:value={answers[answerKey(q.id)]}
                  disabled={busy || blockedByCliDaemon}
                  data-testid="clarification-answer-{q.id}"
                ></textarea>
              </label>
            {/each}
            <div class="flex flex-wrap items-center justify-end gap-2">
              {#if requiresAck && !ack}
                <p class="me-auto text-2xs text-warn" data-testid="clarification-ack-hint">
                  {i18n.t("decision.ackHint")}
                </p>
              {/if}
              <button
                type="submit"
                class="btn btn-sm btn-primary"
                disabled={busy || !ackSatisfied || blockedByCliDaemon || answered.length === 0}
                data-testid="clarification-submit"
              >
                {busy && submittingId === "accept" ? i18n.t("decision.recording") : i18n.t("decision.clarifySubmit")}
              </button>
            </div>
          </form>
        {/if}
        {#if isBlockedInstallHosts}
          <div class="mb-2.5 flex flex-col gap-2" data-testid="blocked-install-hosts-card">
            <ul class="divide-y divide-line rounded-lg border border-line bg-surface-2/60 px-3">
              {#each blockedInstallHosts as entry (`${entry.host}:${entry.port}`)}
                {@const key = blockedHostKey(entry)}
                {@const checked = isBlockedHostChecked(entry)}
                <li class="py-2" data-testid="blocked-install-host-row">
                  <label class="flex items-start gap-2 {entry.canAllow ? 'cursor-pointer' : 'cursor-not-allowed opacity-80'}">
                    <input
                      type="checkbox"
                      class="mt-0.5"
                      checked={checked}
                      disabled={busy || !entry.canAllow}
                      data-testid="blocked-install-host-toggle"
                      onchange={(e) => {
                        blockedHostSelected = { ...blockedHostSelected, [key]: e.currentTarget.checked };
                      }}
                    />
                    <span class="min-w-0 flex-1">
                      <span class="flex flex-wrap items-center gap-1.5">
                        <code class="font-mono text-xs text-fg" dir="ltr">{formatInstallHost(entry.host, entry.port)}</code>
                        {#if entry.requester}
                          <span class="rounded bg-surface px-1.5 py-0.5 font-mono text-2xs text-muted" dir="ltr">
                            {i18n.t("installHosts.blocked.requestedBy", { requester: entry.requester })}
                          </span>
                        {/if}
                      </span>
                      <span class="mt-0.5 block text-2xs text-muted">{i18n.t(BLOCKED_HOST_REASON_KEY[entry.reason])}</span>
                    </span>
                  </label>
                </li>
              {/each}
            </ul>

            <p class="rounded bg-warn/10 px-2.5 py-1.5 text-2xs leading-relaxed text-warn" data-testid="blocked-install-hosts-warning">
              {i18n.t("installHosts.dataWarning")}
            </p>

            {#if decision.blockedInstallUpstreamProxy}
              <p class="rounded bg-surface-2 px-2.5 py-1.5 text-2xs leading-relaxed text-muted" data-testid="blocked-install-upstream-proxy">
                {i18n.t("installHosts.blocked.upstreamProxyNotice")}
              </p>
            {/if}

            {#if blockedInstallHosts.some((h) => h.canAllow)}
              <label class="flex items-center gap-2 text-2xs text-muted">
                <span>{i18n.t("installHosts.scope.label")}</span>
                <select
                  class="field !h-7 text-xs"
                  bind:value={blockedHostScope}
                  disabled={busy}
                  data-testid="blocked-install-host-scope"
                >
                  <option value="project">
                    {project
                      ? i18n.t("installHosts.scope.projectNamed", { project })
                      : i18n.t("installHosts.scope.project")}
                  </option>
                  <option value="computer">{i18n.t("installHosts.scope.computer")}</option>
                </select>
              </label>
            {/if}

            <div class="flex flex-wrap items-center gap-1.5">
              {#if blockedInstallHosts.some((h) => h.canAllow)}
                <button
                  type="button"
                  class="btn btn-sm btn-primary"
                  disabled={busy || selectedAllowInstallHosts.length === 0}
                  data-testid="blocked-install-allow-retry"
                  onclick={() =>
                    void submitBlockedInstallHosts("accept", {
                      allowInstallHosts: selectedAllowInstallHosts,
                    })}
                >
                  {blockedAllowLabel(selectedAllowInstallHosts.length)}
                </button>
              {/if}
              <button
                type="button"
                class="btn btn-sm btn-ghost text-muted"
                disabled={busy}
                data-testid="blocked-install-run-unconfined"
                onclick={() => void submitBlockedInstallHosts("accept", { runUnconfined: true })}
              >
                {i18n.t("installHosts.blocked.runUnconfined")}
              </button>
              <button
                type="button"
                class="btn btn-sm btn-ghost text-muted hover:text-danger"
                disabled={busy}
                data-testid="blocked-install-decline"
                onclick={() => void submitBlockedInstallHosts("reject")}
              >
                {i18n.t("installHosts.blocked.skipInstall")}
              </button>
            </div>
          </div>
        {/if}
        {#if isRepoConfirm}
          <div class="mb-2.5 flex flex-col gap-2" data-testid="repo-confirm-card">
            <div class="flex flex-wrap items-center gap-1.5">
              <button
                type="button"
                class="btn btn-sm btn-primary"
                disabled={busy}
                onclick={() => void submitRepoConfirm("accept", { repoChoice: "confirm" })}
                data-testid="repo-confirm-yes"
              >
                {decision.repoConfirm?.repo
                  ? i18n.t("decision.repoConfirm.yes", { repo: decision.repoConfirm.repo })
                  : i18n.t("decision.repoConfirm.yesGeneric")}
              </button>
              <button
                type="button"
                class="btn btn-sm btn-ghost"
                disabled={busy}
                onclick={() => {
                  choosingOtherRepo = !choosingOtherRepo;
                  if (choosingOtherRepo && !otherRepoInput) {
                    otherRepoInput = decision.repoConfirm?.repo ?? "";
                  }
                }}
                data-testid="repo-confirm-other-toggle"
              >
                {i18n.t("decision.repoConfirm.chooseOther")}
              </button>
              <button
                type="button"
                class="btn btn-sm btn-ghost"
                disabled={busy}
                onclick={() =>
                  void submitRepoConfirm("accept", {
                    repoChoice: "local_only",
                    rememberLocalOnly,
                  })}
                data-testid="repo-confirm-local-only"
              >
                {i18n.t("decision.repoConfirm.localOnly")}
              </button>
              <button
                type="button"
                class="btn btn-sm btn-ghost text-muted hover:text-danger"
                disabled={busy}
                onclick={() => void submitRepoConfirm("reject")}
                data-testid="repo-confirm-reject"
              >
                {i18n.t("common.cancel")}
              </button>
            </div>
            <label class="flex items-center gap-1.5 text-2xs text-muted">
              <input
                type="checkbox"
                bind:checked={rememberLocalOnly}
                disabled={busy}
                data-testid="repo-confirm-remember-local"
              />
              <span>{i18n.t("decision.repoConfirm.rememberLocalOnly")}</span>
            </label>
            {#if choosingOtherRepo}
              <form
                class="flex items-center gap-1.5"
                onsubmit={(e) => {
                  e.preventDefault();
                  if (otherRepoInput.trim()) {
                    void submitRepoConfirm("accept", { repoChoice: "other", repo: otherRepoInput.trim() });
                  }
                }}
              >
                <input
                  {...plainText}
                  type="text"
                  class="field !h-7 flex-1 font-mono text-xs"
                  placeholder="owner/repository"
                  bind:value={otherRepoInput}
                  disabled={busy}
                  data-testid="repo-confirm-other-input"
                />
                <button
                  type="submit"
                  class="btn btn-sm btn-primary"
                  disabled={busy || !otherRepoInput.trim()}
                  data-testid="repo-confirm-other-submit"
                >
                  {i18n.t("connectors.projectRepo.confirmBtn")}
                </button>
              </form>
            {/if}
          </div>
        {/if}
        {#if isTestCommand}
          <form
            class="mb-2.5 flex flex-col gap-2"
            data-testid="test-command-form"
            onsubmit={(e) => {
              e.preventDefault();
              if (confirmValue.trim() && !testCommandLoading) void submit("accept");
            }}
          >
            {#if !lintOnly}
            <label class="flex flex-col gap-1 text-2xs text-muted">
              <span class="text-xs text-fg" data-testid="test-command-status" aria-live="polite">
                {testCommandLoading
                  ? i18n.t("decision.testCommandLoading")
                  : testCommandFailed
                    ? i18n.t(decision.workflowId ? "decision.testCommandLoadFailed" : "decision.testCommandCannotLoad")
                    : decision.testCommandCandidates?.length
                      ? i18n.t("decision.testCommandAsk")
                      : i18n.t("decision.testCommandNone")}
              </span>
              <input {...plainText}
                type="text"
                class="field w-full font-mono text-xs"
                autocomplete="off"
                list="test-command-candidates-{decision.id}"
                placeholder={i18n.t("decision.testCommandPlaceholder")}
                value={commandValue}
                oninput={(e) => (command = e.currentTarget.value)}
                disabled={busy || blockedByCliDaemon || testCommandLoading}
                data-testid="test-command-input"
              />
              {#if (decision.testCommandCandidates?.length ?? 0) > 1}
                <datalist id="test-command-candidates-{decision.id}">
                  {#each decision.testCommandCandidates ?? [] as c (c)}
                    <option value={c}></option>
                  {/each}
                </datalist>
              {/if}
            </label>
            {/if}
            {#if lintOffered}
              <label class="flex flex-col gap-1 text-2xs text-muted">
                <span class="text-xs text-fg">{i18n.t(lintOnly ? "decision.testCommandLintOnlyAsk" : "decision.testCommandLintAsk")}</span>
                <input {...plainText}
                  type="text"
                  class="field w-full font-mono text-xs"
                  autocomplete="off"
                  value={lintValue}
                  oninput={(e) => (lintCommand = e.currentTarget.value)}
                  disabled={busy || blockedByCliDaemon || testCommandLoading}
                  data-testid="test-command-lint-input"
                />
              </label>
            {/if}
            <div class="flex justify-end gap-2">
              {#if testCommandFailed && decision.workflowId}
                {@const workflowId = decision.workflowId}
                <button
                  type="button"
                  class="btn btn-sm"
                  disabled={busy}
                  data-testid="test-command-retry"
                  onclick={() => void daemon.loadTestCommandCandidates(workflowId)}
                >
                  {i18n.t("decision.testCommandRetry")}
                </button>
              {/if}
              <button
                type="submit"
                class="btn btn-sm btn-primary"
                disabled={busy || !ackSatisfied || blockedByCliDaemon || testCommandLoading || !confirmValue.trim()}
                data-testid="test-command-confirm"
              >
                {busy && submittingId === "accept" ? i18n.t("decision.recording") : i18n.t("decision.testCommandConfirm")}
              </button>
            </div>
          </form>
        {/if}
        {#if offersOverride}{@render responseAlerts()}{/if}
        {#if visibleOptions.length}
          <div class="flex flex-wrap items-center gap-2" role="group" aria-label={i18n.t("decision.options", { title: displayTitle })} data-testid="decision-actions">
            {#each visibleOptions as o (o.id)}
              {@const activePending = pendingOption === o.id}
              <button
                type="button"
                class="btn btn-sm {isPrimaryOption(o) ? 'btn-primary' : activePending ? 'border-accent bg-active' : ''}"
                disabled={busy || (optionRequiresAck(o) && !ack) || blockedByCliDaemon || testCommandLoading}
                title={blockedByCliDaemon ? "Restart Tamma to manage settings." : o.detail}
                data-testid="decision-option-{o.id}"
                onclick={() => clickSingleOption(o)}
              >
                {busy && submittingId === o.id
                  ? i18n.t("decision.recording")
                  : isRequestChangesReview && o.id === "accept"
                    ? i18n.t(reviewKind === "plan" ? "decision.acceptAnywayPlan" : "decision.acceptAnyway")
                  : escalation?.designAllow && o.id === "accept"
                    ? i18n.t("designBudget.card.allow")
                  : escalation?.question && o.id === "request_revision"
                    ? i18n.t("decision.escalation.reply")
                  : questions.length && o.id === "request_revision"
                    ? i18n.t("decision.clarifyReply")
                    : optionLabel(decision, o)}
              </button>
            {/each}
          </div>
        {/if}
        {#if pendingChoice}
          <div class="mt-2.5 rounded-lg border border-line bg-surface-2 p-2.5" data-testid="decision-confirm">
            {#if needsFeedback}
              <label class="flex flex-col gap-1 text-2xs text-muted">
                <span>{i18n.t(replying ? "decision.escalation.answer" : decision.notDone ? "decision.notDoneNoteLabel" : "decision.feedbackLabel")}</span>
                <textarea {...plainText}
                  rows="2"
                  class="field h-auto w-full resize-y py-1.5 text-xs"
                  placeholder={replying ? undefined : i18n.t(decision.notDone ? "decision.notDoneNotePlaceholder" : "decision.feedbackPlaceholder")}
                  bind:value={feedback}
                  disabled={busy}
                  data-testid="decision-feedback"
                ></textarea>
              </label>
            {:else if pendingChoice.id === "accept" && isRequestChangesReview}
              <p class="text-xs text-warn" data-testid="decision-request-changes-warning">
                {reviewIssueCount === 1
                  ? i18n.t("decision.acceptAnywayWarningOne")
                  : reviewIssueCount > 1
                    ? i18n.t("decision.acceptAnywayWarningCount", { count: reviewIssueCount })
                    : i18n.t("decision.acceptAnywayWarning")}
              </p>
            {:else}
              <p class="text-xs text-muted">{i18n.t("decision.confirmDestructive", { label: pendingChoice.label })}</p>
            {/if}
            <div class="mt-2 flex items-center justify-end gap-2">
              <button
                type="button"
                class="btn btn-sm btn-ghost"
                disabled={busy}
                data-testid="decision-confirm-cancel"
                onclick={() => {
                  pendingOption = null;
                  feedback = "";
                }}
              >
                {i18n.t("common.cancel")}
              </button>
              <button
                type="button"
                class="btn btn-sm {isDestructiveOption(pendingChoice) || (pendingChoice.id === 'accept' && isRequestChangesReview) ? 'btn-danger' : 'btn-primary'}"
                disabled={!canConfirmPending}
                data-testid="decision-confirm-submit"
                onclick={() => void submit(pendingChoice.id)}
              >
                {busy ? i18n.t("decision.recording") : i18n.t(replying ? "decision.escalation.send" : "decision.confirmAction")}
              </button>
            </div>
          </div>
        {/if}
      </footer>
    {/if}
  {/if}
  {#if repoConfirmNotice}
    <p
      class="mt-2 rounded border border-warn/35 bg-warn/10 px-2.5 py-1.5 text-xs text-ink"
      role="status"
      data-testid="repo-confirm-notice"
    >
      {repoConfirmNotice}
    </p>
  {/if}
</article>
