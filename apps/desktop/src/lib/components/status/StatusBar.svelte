<!--
  Persistent bottom status bar (D6-2 AC1, AC10, AC11). Rendered by App.svelte
  OUTSIDE the pane group, so no window state, canvas mode, Zen, theme or
  density can hide it. The escalation badge is a product invariant: it is
  rendered unconditionally (also at zero) and reads `daemon.pendingDecisions`
  directly — snooze/pin/archive cannot affect it. Do not make it conditional.
-->
<script lang="ts">
  import { tick } from "svelte";
  import { requestQuit } from "../../shell/quit";
  import { i18n } from "../../i18n/i18n.svelte";
  import { reversible } from "../../reversible/actions.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { tammaAi } from "../../brain/brain.svelte";
  import { isCrossCompanyRecovery } from "../../usage/handoff";
  import { connectionTitle } from "../../welcome/start-error";
  import AutonomyDial from "../canvas/AutonomyDial.svelte";
  import Icon from "../primitives/Icon.svelte";

  const pending = $derived(daemon.pendingDecisions.length + daemon.approvals.length);
  const failovers = $derived(daemon.state.failover.length);
  const lastFailover = $derived(daemon.state.failover.at(-1) ?? null);
  const recovered = $derived(isCrossCompanyRecovery(lastFailover, daemon.state.accounts));
  const accountName = (id: string) => {
    const a = daemon.state.accounts.find((x) => x.id === id);
    return a ? `${a.provider} ${a.account}`.trim() : id;
  };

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

  async function openApproval() {
    const first = daemon.approvals[0];
    if (!first) return;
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

  <button
    type="button"
    class="flex h-6 items-center gap-1 rounded-control px-2 transition-colors hover:bg-hover hover:text-fg"
    data-testid="failover-indicator"
    aria-label={recovered && lastFailover ? i18n.t("status.recovered", { to: accountName(lastFailover.to) }) : i18n.t("status.failovers", { count: failovers })}
    title={recovered && lastFailover ? i18n.t("status.recovered", { to: accountName(lastFailover.to) }) : i18n.t("status.failovers", { count: failovers })}
    onclick={() => ui.openUsage("limits")}
  >
    <Icon name="swap" size={13} /><span class="font-mono tabular-nums">{failovers}</span>
    {#if recovered}<span class="text-ok" data-testid="recovered-indicator">{i18n.t("status.switchedBack")}</span>{/if}
  </button>

  {#if daemon.approvals.length}
    <button type="button" class="btn btn-sm text-warn" onclick={openApproval} data-testid="status-approvals">Waiting on you ({daemon.approvals.length})</button>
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

{#if ui.policyToast}
  {@const toast = ui.policyToast}
  <div class="pop-surface fixed bottom-9 start-3 z-50 flex max-w-md items-start gap-2 px-3 py-2.5 text-xs" role="status" data-testid="policy-toast">
    <Icon name="sliders" size={14} class="mt-px shrink-0 text-faint" />
    <div class="min-w-0 flex-1">
      <p class="font-medium">{i18n.t("policy.toastTitle", { old: toast.change.old ?? "—", new: toast.change.new, surface: toast.change.surface })}</p>
      <p class="mt-0.5 text-muted">{i18n.t("policy.toastBody", { list: toast.workflows.join(", ") })}</p>
    </div>
    <button type="button" class="-m-1 flex size-6 shrink-0 items-center justify-center rounded text-muted hover:bg-surface-2" aria-label={i18n.t("common.dismiss")} onclick={() => (ui.policyToast = null)} data-testid="policy-toast-dismiss"><Icon name="x" size={13} /></button>
  </div>
{/if}
