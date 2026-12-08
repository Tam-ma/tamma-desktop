<!--
  First-run Welcome & local discovery (D6-1). A projection consumer, not a
  state owner: everything shown comes from the daemon connection,
  `worktree.list`, each coding tool's own check (`provider.detect`) and the
  provider accounts; wizard-local state is only the
  step position and draft choices (resumable, every step skippable). Each
  source renders an explicit state — checking / ready / unavailable / missing
  — and never fake progress. The initial dial goes through the SAME policy
  command as the status bar (`surface: welcome`).
-->
<script lang="ts">
  import AddProjectPrompt from "../shell/AddProjectPrompt.svelte";
  import { announcer } from "../../a11y/announcer.svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import { normalizeWorktrees } from "../../inspect/pr";
  import { selectTransport } from "../../ipc/select";
  import { AUTONOMY_MAX, AUTONOMY_MIN } from "../../ipc/types";
  import { effectSummary, shortList } from "../../policy/dial";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui, type ThemePref } from "../../stores/ui.svelte";
  import { safeDetail, startErrorCode, startErrorCopy } from "../../welcome/start-error";
  import { accountItems, cliItems, daemonItem, loadProgress, PROVIDER_CLI_DRIVERS, repoItems, resumeStep, saveProgress, toolDetections, WELCOME_STEPS, type DiscoveryItem, type DiscoveryState, type WelcomeStep, type WorktreeRow } from "../../welcome/discovery";
  import { probeAllDrivers, probeProviderCli, providerSettingsStore } from "../settings/providers/providerStore.svelte";
  import type { ProviderDetection } from "../settings/providers/providerStatus";
  import Icon, { type IconName } from "../primitives/Icon.svelte";

  const storage = (() => {
    try {
      return typeof localStorage === "undefined" ? null : localStorage;
    } catch {
      return null;
    }
  })();
  const initialProgress = loadProgress(storage);
  let progress = $state(initialProgress);
  let step = $state<WelcomeStep>(resumeStep(initialProgress));
  let worktrees = $state<WorktreeRow[] | null>(null);
  let repoError = $state<string | null>(null);
  let ignored = $state<string[]>([]);
  let dial = $state(daemon.state.autonomy);
  $effect(() => { dial = daemon.state.autonomy; });
  let dialReceipt = $state<string | null>(null);
  let detailsOpen = $state(false);

  const daemonState = $derived(daemonItem(daemon.connection, daemon.state.live));
  const startCode = $derived(startErrorCode(daemon.connection, daemon.state.live));
  /** The refused folder, for the folder-access message only. */
  const startFolder = $derived(startCode === "START.FOLDER_ACCESS" ? (daemon.connection.errorFolder ?? null) : null);
  const startCopy = $derived(startCode ? startErrorCopy(startCode, startFolder) : null);
  const retry = $derived(daemon.retry);
  const retrying = $derived(retry?.phase === "running");
  const repos = $derived(repoItems(daemon.state.projects, worktrees, repoError).filter((r) => !ignored.includes(r.id)));
  const loadingAccounts = $derived(daemon.connection.phase === "connecting" || daemon.connection.phase === "idle");
  /**
   * Each coding tool's own check (by driver): run once when the providers step shows while
   * Tamma is connected, again after a reconnect, and on "Check again". Re-rendering or coming
   * back to the step doesn't run it again. A check that fails leaves no result for that tool
   * ("unavailable", never "Not found"). An account whose program was chosen by its file
   * ("Choose the file…") is checked as that account, so the file chosen counts.
   */
  let cliCheck = $state<"idle" | "running" | "done">("idle");
  let detections = $state<Record<string, ProviderDetection> | null>(null);
  function checkTools(): void {
    cliCheck = "running";
    const chosen = providerSettingsStore.instances.filter((i) => i.binaryPath?.trim());
    void Promise.all([
      probeAllDrivers(PROVIDER_CLI_DRIVERS, true),
      Promise.all(
        chosen.map(async (i) => ({
          driver: i.driver,
          detection: await probeProviderCli({ instanceId: i.instanceId, driver: i.driver, binary: i.binaryPath, daemonOnline: true }),
        })),
      ),
    ])
      // Both probes catch their own failures (an unchecked tool reads as unavailable).
      .then(([byDriver, byAccount]) => {
        detections = toolDetections(byDriver, byAccount);
      })
      .finally(() => {
        cliCheck = "done";
      });
  }
  $effect(() => {
    if (step !== "providers" || daemon.connection.phase !== "connected" || cliCheck !== "idle") return;
    checkTools();
  });
  // Disconnected: checked again once Tamma is back.
  $effect(() => {
    if (daemon.connection.phase !== "connected" && cliCheck === "done") cliCheck = "idle";
  });
  const clis = $derived(cliItems(daemon.state.accounts, detections, loadingAccounts || cliCheck === "running" || (cliCheck === "idle" && daemon.connection.phase === "connected")));
  const accounts = $derived(accountItems(daemon.state.accounts));
  const brief = (labels: readonly string[]): string => {
    const { list, more } = shortList(labels);
    return more ? i18n.t("dial.andMore", { list, count: more }) : list;
  };
  const summary = $derived(effectSummary(daemon.state.actionCatalog, dial));

  $effect(() => {
    if (daemon.connection.phase !== "connected" || worktrees !== null || repoError !== null) return;
    void (async () => {
      try {
        const rows = normalizeWorktrees(await daemon.request("daemon_call", { op: { op: "worktree_list" } }));
        worktrees = rows.map((w) => ({ worktree_id: w.id, branch: w.branch }));
        announcer.announce("workflow", { name: i18n.t("welcome.step.repos"), status: i18n.t("welcome.discovered", { count: daemon.registeredProjectCount }) });
      } catch (e) {
        repoError = i18n.t("welcome.repoError", { reason: e instanceof Error ? e.message : String(e) });
        announcer.announce("error", { message: repoError });
      }
    })();
  });

  const STEP_META: Record<WelcomeStep, { icon: IconName }> = {
    daemon: { icon: "server" },
    repos: { icon: "branch" },
    providers: { icon: "cpu" },
    scratch: { icon: "circleDashed" },
    dial: { icon: "sliders" },
    theme: { icon: "sun" },
  };
  const STATE_META: Record<DiscoveryState, { icon: IconName; cls: string }> = {
    checking: { icon: "circleDashed", cls: "text-muted" },
    ready: { icon: "checkCircle", cls: "text-ok" },
    unavailable: { icon: "alert", cls: "text-warn" },
    missing: { icon: "x", cls: "text-faint" },
  };

  function persist(): void {
    saveProgress(storage, progress);
  }
  function complete(s: WelcomeStep, how: "done" | "skipped"): void {
    progress = { ...progress, [how]: [...new Set([...progress[how], s])] };
    persist();
    const i = WELCOME_STEPS.indexOf(s);
    const next = WELCOME_STEPS[i + 1];
    if (next) step = next;
    else finish();
  }
  function finish(): void {
    progress = { ...progress, finished: true };
    persist();
    ui.closeView();
  }
  /** Retry is offered for any failure the host could act on, even when `connect()` failed before it said it was native. */
  const canRetry = $derived(retrying || (startCode !== null && startCode !== "START.DESKTOP_ONLY"));
  async function retryDaemon(): Promise<void> {
    // The button stays focusable while busy (aria-disabled), so a second press lands here.
    if (retrying) return;
    const outcome = await daemon.retryConnection(selectTransport());
    if (outcome === "connected") announcer.announce("transport", { state: "connected" });
    else if (outcome === "failed") announcer.announce("error", { message: i18n.t("welcome.retryFailed", { code: daemon.retry?.code ?? "START.UNKNOWN" }) });
  }
  async function confirmDial(): Promise<void> {
    dialReceipt = null;
    try {
      const value = await daemon.setAutonomy(dial, "welcome");
      dialReceipt = i18n.t("welcome.dialCommitted", { value });
      complete("dial", "done");
    } catch (e) {
      dialReceipt = String(e);
    }
  }
  function promoteScratch(): void {
    const scratch = daemon.scratch;
    if (!scratch) return;
    daemon.selectProject(scratch.id);
    ui.setDraft(scratch.id, i18n.t("welcome.promoteDraft"));
    complete("scratch", "done");
    ui.closeView();
  }
  const THEMES: ThemePref[] = ["system", "light", "dark"];
</script>

{#snippet itemRow(item: DiscoveryItem)}
  {@const m = STATE_META[item.state]}
  <li class="flex items-center gap-2 rounded-lg border border-line px-3 py-2 text-xs" data-testid="discovery-{item.id}" data-state={item.state}>
    <Icon name={m.icon} size={14} class={m.cls} />
    <span class="min-w-0 flex-1 truncate font-medium">{item.label}</span>
    {#if item.detail}<span class="max-w-[50%] truncate text-muted" title={item.detail}>{item.detail}</span>{/if}
    <span class="chip !h-5 text-2xs {m.cls}">{i18n.t(`discovery.${item.state}`)}</span>
  </li>
{/snippet}

<div class="mx-auto flex max-w-3xl flex-col gap-4 p-5" data-testid="welcome">
  {#if !daemon.state.projects.some(p => !p.scratch)}<AddProjectPrompt />{/if}
  <p class="text-sm text-muted">{i18n.t("welcome.intro")}</p>
  <ol class="flex flex-wrap gap-1.5" aria-label={i18n.t("welcome.steps")}>
    {#each WELCOME_STEPS as s, i (s)}
      {@const isDone = progress.done.includes(s)}
      {@const isSkipped = progress.skipped.includes(s)}
      <li>
        <button type="button" class="chip {step === s ? 'border-accent text-accent' : ''}" aria-current={step === s ? "step" : undefined} onclick={() => (step = s)} data-testid="welcome-step-{s}">
          <span class="font-mono text-2xs">{i + 1}</span>
          <Icon name={isDone ? "check" : STEP_META[s].icon} size={12} />{i18n.t(`welcome.step.${s}`)}
          {#if isSkipped}<span class="text-faint">· {i18n.t("welcome.skipped")}</span>{/if}
        </button>
      </li>
    {/each}
  </ol>

  <section class="card flex flex-col gap-3 p-4" aria-labelledby="welcome-step-title" data-testid="welcome-step" data-step={step}>
    <h2 id="welcome-step-title" class="flex items-center gap-2 text-sm font-semibold"><Icon name={STEP_META[step].icon} size={16} class="text-faint" />{i18n.t(`welcome.step.${step}`)}</h2>

    {#if step === "daemon"}
      <!-- No architecture lesson here: say only what the person can see or do. -->
      <div class="flex flex-col gap-2.5" data-testid="discovery-daemon" data-state={retrying ? "checking" : daemonState.state}>
        {#if retrying}
          <p class="flex items-center gap-2 text-[13px] text-muted" role="status" data-testid="welcome-retry-progress"><Icon name="refresh" size={14} class="shrink-0 animate-spin" />{i18n.t("welcome.retryRunning")}</p>
        {:else if daemonState.state === "checking"}
          <p class="text-[13px] text-muted" role="status">{i18n.t("welcome.daemonStarting")}</p>
        {:else if daemonState.state === "unavailable"}
          <p class="flex items-center gap-2 text-[13px] text-warn" role="alert"><Icon name="alert" size={14} class="shrink-0" />{i18n.t("welcome.daemonUnavailable")}</p>
          {#if startCode && startCopy}
            <!-- The code and the catalogue's reason, never the raw message (#241). -->
            <p class="text-[13px]" data-testid="welcome-start-reason" data-code={startCode}>
              <code class="rounded-control bg-surface-2 px-1.5 py-0.5 font-mono text-2xs" aria-label="{i18n.t('welcome.errorCode')} {startCode}" data-testid="welcome-start-code">{startCode}</code>
              <span class="ms-1.5">{i18n.t(startCopy.reason, startFolder ? { folder: startFolder } : {})}</span>
            </p>
            <p class="text-xs text-muted" data-testid="welcome-start-next">{i18n.t("welcome.nextStep", { step: i18n.t(startCopy.next) })}</p>
          {/if}
          {#if daemonState.detail}
            <!-- A real button, not <details>: WebKit's accessibility tree gives the native disclosure no name (#240). -->
            <div class="text-xs text-muted">
              <button type="button" class="flex cursor-pointer select-none items-center gap-1" aria-expanded={detailsOpen} aria-controls="welcome-start-details-body" onclick={() => (detailsOpen = !detailsOpen)} data-testid="welcome-start-details">
                <Icon name={detailsOpen ? "chevronDown" : "chevronRight"} size={12} class="rtl:-scale-x-100" />{detailsOpen ? i18n.t("welcome.detailsHide") : i18n.t("welcome.detailsShow")}
              </button>
              {#if detailsOpen}
                <p id="welcome-start-details-body" class="mt-1.5 rounded-control bg-surface-2 px-2.5 py-2 font-mono break-words" data-testid="welcome-start-details-body">{startCode ? `${startCode} · ` : ""}{safeDetail(daemonState.detail)}</p>
              {/if}
            </div>
          {/if}
        {:else}
          <p class="flex items-center gap-2 text-[13px]"><Icon name="checkCircle" size={14} class="shrink-0 text-ok" />{i18n.t("welcome.daemonReady")}</p>
        {/if}
        <!--
          One button for the whole retry: it stays mounted while retrying (aria-disabled,
          not disabled, so focus stays on it) and is gated on the failure, not on `native`.
        -->
        {#if canRetry}
          <button type="button" class="btn btn-sm btn-primary self-start aria-disabled:opacity-60" aria-disabled={retrying} aria-busy={retrying} onclick={() => void retryDaemon()} data-testid="welcome-retry"><Icon name="refresh" size={13} class={retrying ? "animate-spin" : ""} />{retrying ? i18n.t("welcome.retrying") : i18n.t("welcome.retry")}</button>
        {/if}
        <!-- The last result, while it still matches what is on screen. -->
        {#if !retrying && retry && (retry.phase === "connected" ? daemonState.state === "ready" : daemonState.state === "unavailable")}
          <p class="text-xs {retry.phase === 'connected' ? 'text-ok' : 'text-warn'}" role="status" data-testid="welcome-retry-result" data-result={retry.phase}>
            {retry.phase === "connected" ? i18n.t("welcome.retryConnected") : i18n.t("welcome.retryFailed", { code: retry.code ?? "START.UNKNOWN" })}
          </p>
        {/if}
      </div>
    {:else if step === "repos"}
      <p class="text-xs text-muted">{i18n.t("welcome.reposBody")}</p>
      <ul class="flex flex-col gap-1.5">
        {#each repos as r (r.id)}
          <div class="flex items-center gap-2">
            <div class="min-w-0 flex-1">{@render itemRow(r)}</div>
            {#if r.state === "ready"}<button type="button" class="btn btn-sm btn-ghost" onclick={() => (ignored = [...ignored, r.id])} data-testid="welcome-ignore-{r.id}">{i18n.t("welcome.ignore")}</button>{/if}
          </div>
        {/each}
      </ul>
      <p class="text-2xs text-faint">{i18n.t("welcome.scanNote")}</p>
    {:else if step === "providers"}
      <p class="text-xs text-muted">{i18n.t("welcome.providersBody")}</p>
      <ul class="grid gap-1.5 sm:grid-cols-2">
        {#each clis as c (c.id)}
          <div class="flex items-center gap-2">
            <div class="min-w-0 flex-1">{@render itemRow(c)}</div>
            {#if c.state === "missing" && c.driver}
              {@const driver = c.driver}
              <button type="button" class="btn btn-sm btn-ghost" onclick={() => ui.addProviderAccount(driver)} data-testid="welcome-choose-{c.id}">{i18n.t("provider.tool.chooseFile")}</button>
            {/if}
          </div>
        {/each}
      </ul>
      <button type="button" class="btn btn-sm self-start" disabled={cliCheck === "running" || daemon.connection.phase !== "connected"} onclick={checkTools} data-testid="welcome-check-tools">{i18n.t("provider.tool.checkAgain")}</button>
      {#if accounts.length}
        <h3 class="eyebrow">{i18n.t("welcome.accounts")}</h3>
        <ul class="flex flex-col gap-1.5">{#each accounts as a (a.id)}
{@render itemRow(a)}{/each}</ul>
      {/if}
      <p class="flex items-start gap-1.5 text-2xs text-muted"><Icon name="key" size={12} class="mt-px shrink-0" />{i18n.t("welcome.credentials")}</p>
      <button type="button" class="btn btn-sm btn-primary self-start" onclick={() => ui.showSettings("ai-accounts", "accounts")} data-testid="welcome-sign-in">{i18n.t("welcome.signIn")}</button>
    {:else if step === "scratch"}
      <p class="text-xs text-muted">{i18n.t("welcome.scratchBody")}</p>
      {#if daemon.scratch}
        <ul>{@render itemRow({ id: "scratch", label: daemon.scratch.name, state: "ready", detail: i18n.t("welcome.scratchReady") })}</ul>
        <button type="button" class="btn btn-sm self-start" onclick={promoteScratch} data-testid="promote-scratch"><Icon name="arrowUp" size={13} />{i18n.t("welcome.promote")}</button>
      {:else}
        <ul>{@render itemRow({ id: "scratch", label: i18n.t("welcome.step.scratch"), state: daemon.connection.phase === "connected" ? "missing" : "checking", detail: "" })}</ul>
      {/if}
    {:else if step === "dial"}
      <p class="text-xs text-muted">{i18n.t("welcome.dialBody")}</p>
      <label class="flex items-center gap-3 text-xs">
        <span class="w-24 text-muted">{i18n.t("dial.title")}</span>
        <input type="range" min={AUTONOMY_MIN} max={AUTONOMY_MAX} step="1" bind:value={dial} class="flex-1" data-testid="welcome-dial" aria-valuetext={i18n.t("dial.valuetext", { value: dial })} />
        <span class="w-8 font-mono text-base font-semibold tabular-nums">{dial}</span>
      </label>
      <p class="rounded-lg bg-surface-2 px-2.5 py-2 text-xs" data-testid="welcome-dial-effect">
        {#if summary.unavailable}{i18n.t("dial.catalogUnavailable")}{:else}{i18n.t("dial.at", { value: dial })} {summary.auto.length ? i18n.t("dial.autoList", { list: brief(summary.auto) }) : i18n.t("dial.everyGate")}{#if summary.floor.length} · {i18n.t("dial.floor", { list: brief(summary.floor) })}{/if}{/if}
      </p>
      <button type="button" class="btn btn-sm btn-primary self-start" onclick={() => void confirmDial()} data-testid="welcome-dial-confirm">{i18n.t("welcome.dialConfirm", { value: dial })}</button>
      <p class="text-xs text-muted">{i18n.t("dial.explanation")}</p>
      {#if dialReceipt}<p class="text-xs text-muted" role="status">{dialReceipt}</p>{/if}
      <button type="button" class="self-start text-xs text-accent underline underline-offset-2" onclick={() => ui.showSettings("automation", "autonomy")} data-testid="welcome-dial-settings">Change this any time in Settings → Automation → Autonomy</button>
    {:else if step === "theme"}
      <p class="text-xs text-muted">{i18n.t("welcome.themeBody")}</p>
      <div class="seg self-start" role="radiogroup" aria-label={i18n.t("prefs.theme")}>
        {#each THEMES as th (th)}
          <button type="button" role="radio" aria-checked={ui.theme === th} onclick={() => ui.setTheme(th)} data-testid="welcome-theme-{th}">{i18n.t(`prefs.theme.${th}`)}</button>
        {/each}
      </div>
      <button type="button" class="self-start text-xs text-accent underline underline-offset-2" onclick={() => ui.showSettings("appearance", "theme")} data-testid="welcome-theme-settings">Change this any time in Settings → Appearance</button>
    {/if}

    <div class="mt-2 flex items-center gap-2 border-t border-line pt-3">
      <button type="button" class="btn btn-sm btn-ghost" onclick={() => complete(step, "skipped")} data-testid="welcome-skip">{i18n.t("welcome.skip")}</button>
      <button type="button" class="btn btn-sm btn-ghost" onclick={finish} data-testid="welcome-skip-all">{i18n.t("welcome.skipAll")}</button>
      {#if step !== "dial"}
        <button type="button" class="btn btn-sm btn-primary ms-auto" onclick={() => complete(step, "done")} data-testid="welcome-next">{step === "theme" ? i18n.t("welcome.finish") : i18n.t("welcome.next")}</button>
      {/if}
    </div>
  </section>
</div>
