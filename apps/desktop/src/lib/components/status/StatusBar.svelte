<!--
  Persistent bottom status bar (D6-2 AC1, AC10, AC11). Rendered by App.svelte
  OUTSIDE the pane group, so no window state, canvas mode, Zen, theme or
  density can hide it. The escalation badge is a product invariant: it is
  rendered unconditionally (also at zero) and reads `daemon.pendingCount`
  directly — snooze/pin/archive cannot affect it. Do not make it conditional.
-->
<script lang="ts">
  import { tick } from "svelte";
  import { requestQuit } from "../../shell/quit";
  import { i18n } from "../../i18n/i18n.svelte";
  import { reversible } from "../../reversible/actions.svelte";
  import { approvalRecords } from "../../stores/approval-records.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { openChatQuestion } from "../../threads/navigate";
  import { tammaAi } from "../../brain/brain.svelte";
  import { connectionTitle } from "../../welcome/start-error";
  import AutonomyDial from "../canvas/AutonomyDial.svelte";
  import Icon from "../primitives/Icon.svelte";
  import UsageWidgetPopover from "../usage/UsageWidgetPopover.svelte";
  import ProviderHealth from "./ProviderHealth.svelte";

  let {
    usageWidgetPinned = $bindable(false),
    onUsageWidgetPinChange = undefined,
  }: {
    usageWidgetPinned?: boolean;
    onUsageWidgetPinChange?: ((next: boolean) => void) | undefined;
  } = $props();

  const pending = $derived(daemon.pendingCount);

  type Health = "ok" | "connecting" | "offline";
  const health = $derived.by((): Health => {
    const c = daemon.connection;
    if (c.phase === "connecting" || c.phase === "idle") return "connecting";
    if (c.phase === "error") return "offline";
    return daemon.state.live?.state === "connected" ? "ok" : "offline";
  });

  // IPC heartbeat: a native round trip every 10 s (honest "n/a" without the native host).
  // Report-only: polling never connects or starts the service (only app start, Retry and
  // Reconnect do, and the host's own bounded restart after the service is lost).
  let latency = $state<number | null>(null);
  $effect(() => {
    if (!daemon.connection.native) {
      latency = null;
      return;
    }
    let alive = true;
    const beat = async () => {
      const t0 = performance.now();
      try {
        await daemon.request("daemon_status", { reportOnly: true });
        if (alive) latency = Math.round(performance.now() - t0);
      } catch {
        if (alive) latency = null;
      }
    };
    void beat();
    const id = setInterval(() => void beat(), 10_000);
    return () => {
      alive = false;
      clearInterval(id);
    };
  });
  const latencyTone = $derived(latency === null ? "text-faint" : latency > 150 ? "text-danger" : latency > 50 ? "text-warn" : "text-muted");

  async function openWaiting() {
    const first = daemon.approvals[0];
    if (!first) {
      const question = daemon.pendingQuestions[0];
      if (question) openChatQuestion(question.projectId, question.id);
      else openFirstPending();
      return;
    }
    daemon.selectProject(first.projectId);
    ui.closeView();
    if (first.subThreadId) {
      ui.setDockMode("open");
      ui.setDockPanel("threads");
      ui.dockTab = first.subThreadId;
    }
    await tick();
    const prompt = Array.from(document.querySelectorAll<HTMLElement>("[data-approval-turn]")).find(el =>
      el.dataset["approvalTurn"] === first.turnId && el.dataset["approvalRequest"] === first.requestId);
    prompt?.querySelector("button")?.focus();
  }

  function openFirstPending(): void {
    const first = daemon.pendingDecisions.slice().sort((a, b) => a.at - b.at)[0];
    ui.openView("inbox");
    if (ui.view !== "inbox") ui.view = "inbox";
    if (first) {
      ui.focusDecision = first.id;
      queueMicrotask(() => {
        const card = document.querySelector<HTMLElement>(`[data-testid="reading-room"] [data-testid="decision-${first.id}"] button`);
        card?.focus();
      });
    }
  }

  // Tamma AI mode pill: refreshed whenever the engine connection (re)opens.
  $effect(() => {
    if (daemon.connection.phase === "connected") void tammaAi.refresh();
    else tammaAi.reset({ keepLinkFailure: true });
  });
  const aiPaid = $derived(tammaAi.status?.enabled ?? false);

  // #590: answered approvals the store has not taken yet; it goes once Tamma has written them.
  const recordsDetail = $derived(approvalRecords.waiting === null
    ? i18n.t("status.approvalRecords.detail")
    : approvalRecords.waiting === 1
      ? i18n.t("status.approvalRecords.detailOne")
      : i18n.t("status.approvalRecords.detailCount", { count: approvalRecords.waiting }));

  function toggleLocale(): void {
    i18n.setLocale(i18n.locale === "en" ? "ar" : "en");
  }
</script>

<footer class="flex h-7 shrink-0 items-center gap-0.5 border-t border-line bg-chrome px-2 text-xs text-muted" aria-label={i18n.t("status.region")} data-testid="status-bar" data-focus-region="status" tabindex="-1">
  <span class="flex items-center gap-1.5 px-1.5 {health === 'ok' ? 'text-muted' : health === 'offline' ? 'text-danger' : 'text-warn'}" data-testid="status-health" title={connectionTitle(daemon.connection, daemon.state.live)}>
    <span class="size-1.5 rounded-full {health === 'ok' ? 'bg-ok' : 'bg-current'}" aria-hidden="true"></span>
    {i18n.t(`status.health.${health}`)}
  </span>
  <span class="px-1.5 font-mono {latencyTone}" data-testid="status-latency" title={i18n.t("status.latencyTitle")}>
    {latency === null ? i18n.t("status.latencyNa") : i18n.t("status.latency", { ms: latency })}
  </span>
  {#if latency !== null && latency > 50}
    <button type="button" class="btn btn-sm btn-ghost !h-5" onclick={() => (ui.notice = { level: "info", message: i18n.t("status.diagnose", { ms: latency ?? 0 }) })} data-testid="status-diagnose">{i18n.t("status.diagnoseAction")}</button>
  {/if}

  <span class="mx-1.5 h-3.5 w-px bg-line" aria-hidden="true"></span>
  <AutonomyDial />

  {#if tammaAi.status}
    <button
      type="button"
      class="flex h-6 items-center gap-1 rounded-control px-2 transition-colors hover:bg-hover hover:text-fg {aiPaid ? 'text-fg' : ''}"
      data-testid="tamma-ai-pill"
      data-mode={tammaAi.status.mode}
      aria-label={i18n.t("tammaAi.pill.label", { mode: aiPaid ? i18n.t("tammaAi.pill.paid") : i18n.t("tammaAi.pill.free") })}
      onclick={() => ui.showSettings("tamma-ai")}
    >
      <Icon name="sparkles" size={13} />{aiPaid ? i18n.t("tammaAi.pill.paid") : i18n.t("tammaAi.pill.free")}
      {#if aiPaid && tammaAi.waits.length > 0}
        <span class="ms-1 font-medium text-warn" data-testid="tamma-ai-waits-count">{i18n.t("tammaAi.wait.pillCount", { count: tammaAi.waits.length })}</span>
      {/if}
    </button>
  {/if}

  <button
    type="button"
    class="flex h-6 items-center gap-1 rounded-control px-2 font-medium transition-colors hover:bg-hover {pending > 0 ? 'text-warn' : 'text-muted'}"
    data-testid="escalation-badge"
    aria-label={i18n.t("status.badge", { count: pending })}
    onclick={openFirstPending}
  >
    <Icon name="flag" size={13} /><span class="font-mono tabular-nums">{pending}</span>
  </button>

  <ProviderHealth />
  <UsageWidgetPopover bind:pinned={usageWidgetPinned} onPinChange={onUsageWidgetPinChange} />

  {#if approvalRecords.pending}
    <span role="status" class="flex h-6 shrink-0 items-center gap-1 whitespace-nowrap px-2 font-medium text-warn" data-testid="status-approval-records" title={recordsDetail}>
      <Icon name="alert" size={13} />{i18n.t("status.approvalRecords.label")}<span class="sr-only">{recordsDetail}</span>
    </span>
  {/if}

  {#if pending}
    <button type="button" class="btn btn-sm text-warn" onclick={openWaiting} data-testid="status-approvals">{i18n.t("dock.status.waiting")} ({pending})</button>
  {/if}
  <span class="ms-auto text-faint">{i18n.t("welcome.step.repos")} · {i18n.t("welcome.discovered", { count: daemon.registeredProjectCount })}</span>
  {#if daemon.connection.native}
    <button type="button" class="flex h-6 items-center gap-1 rounded-control px-2 transition-colors hover:bg-hover hover:text-fg" onclick={() => void requestQuit()} data-testid="status-quit">{i18n.t("app.quit")}</button>
  {/if}
  <button type="button" class="flex h-6 items-center gap-1 rounded-control px-2 transition-colors hover:bg-hover hover:text-fg" aria-label={i18n.t("history.title")} onclick={() => { ui.rememberFocus(); reversible.historyOpen = true; }} data-testid="history-button">
    <Icon name="rotateCcw" size={13} /><span class="font-mono tabular-nums">{reversible.history.length}</span>
  </button>
  {#if i18n.availableLocales.length > 1}
    <button type="button" class="flex h-6 items-center gap-1 rounded-control px-2 transition-colors hover:bg-hover hover:text-fg" aria-label={i18n.t("status.language", { lang: i18n.t(i18n.locale === "en" ? "prefs.lang.ar" : "prefs.lang.en") })} onclick={toggleLocale} data-testid="locale-toggle">
      <Icon name="languages" size={13} />{i18n.locale === "en" ? "EN" : "AR"}
    </button>
  {/if}
</footer>
