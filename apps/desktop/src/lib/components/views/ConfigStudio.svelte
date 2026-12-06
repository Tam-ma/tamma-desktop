<script lang="ts">
  import { plainText } from "../../text-entry";
  import { startFailureMessage } from "../../ipc/transport";
  import {
    PRESET_IDS,
    PRESET_META,
    TASK_KINDS,

    cloneConfig,
    diffConfig,
    fromToml,
    markCustom,
    presetConfig,
    resetSection,

    toToml,
    validateConfig,
    type ConfigIssue,
    type ConfigSection,
    type PresetId,
    type StudioConfig,
    type TaskKind,
  } from "../../config/studio";
  import { untrack } from "svelte";
  import { arr, obj } from "../../ipc/daemon-ops";
  import { adaptPreset, ROUTING_ROLE } from "../../config/settings-routing";
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import AgentsMessagingSection from "./AgentsMessagingSection.svelte";
  import ConfigLayersPanel from "./ConfigLayersPanel.svelte";
  import Icon from "../primitives/Icon.svelte";
  import Toggle from "../primitives/Toggle.svelte";

  /**
   * Settings shows the studio one page at a time (lib/settings/pages.ts). With no
   * `page` it renders everything, as before. One instance serves every page, so
   * the draft and its Apply bar carry across them.
   */
  type StudioPage = "presets" | "approvals" | "fallback" | "file" | "layers" | "assistant";
  let { page = undefined }: { page?: StudioPage } = $props();
  const show = (...pages: StudioPage[]): boolean => page === undefined || pages.includes(page);
  const editorPage = $derived(show("approvals", "fallback", "file"));
  const railPage = $derived(show("presets", "fallback", "layers", "assistant"));

  const committed = $derived({...daemon.state.config, autonomy: daemon.state.autonomy});
  let draft = $state<StudioConfig>(cloneConfig(daemon.state.config));
  let mode = $state<"simple" | "power">("simple");
  let tomlText = $state("");
  let tomlIssues = $state<ConfigIssue[]>([]);
  let history = $state<StudioConfig[]>([]);
  let applying = $state(false);
  let message = $state<{ level: "ok" | "error"; text: string } | null>(null);

  // Follow the daemon's committed config while the user has no local edits.
  let lastCommitted = JSON.stringify(daemon.state.config);
  $effect(() => {
    const next = JSON.stringify(committed);
    if (next === lastCommitted) return;
    const wasClean = JSON.stringify(draft) === lastCommitted;
    lastCommitted = next;
    if (wasClean) {
      draft = cloneConfig(committed);
      if (mode === "power") syncToml();
    }
  });

  const issues = $derived(validateConfig(draft, daemon.choices));
  const changes = $derived(diffConfig(committed, draft));
  const dirty = $derived(changes.length > 0);
  const presetDrift = $derived(draft.preset === "custom" ? null : diffConfig(presetConfig(draft.preset), draft).length);

  function edit(mutator: (c: StudioConfig) => void): void {
    const next = cloneConfig(draft);
    mutator(next);
    draft = markCustom(next);
    message = null;
  }

  function choosePreset(id: PresetId): void {
    draft = adaptPreset(presetConfig(id), daemon.choices);
    message = null;
    if (mode === "power") syncToml();
  }

  function reset(section: ConfigSection): void {
    if (section === "general") {
      draft = resetSection(page === undefined ? resetSection(draft, "general") : draft, "review");
      return;
    }
    draft = resetSection(draft, section);
    if (section === "tasks") draft = adaptPreset(draft, daemon.choices);
  }

  function syncToml(): void {
    tomlText = toToml(draft);
    tomlIssues = [];
  }

  function setMode(next: "simple" | "power"): void {
    if (next === "power") syncToml();
    mode = next;
  }

  // The configuration-file page is the text editor; every other page is the visual one.
  $effect(() => {
    if (page === undefined) return;
    const want = page === "file" ? "power" : "simple";
    untrack(() => {
      if (mode !== want) setMode(want);
    });
  });

  function onToml(text: string): void {
    tomlText = text;
    const r = fromToml(text);
    tomlIssues = r.issues;
    if (r.config) draft = r.config;
  }

  async function apply(config: StudioConfig, opts: { undo?: boolean } = {}): Promise<boolean> {
    applying = true;
    message = null;
    const before = cloneConfig(committed);
    try {
      await daemon.applyConfig(cloneConfig(config), revision, mode === "power" ? tomlText : toToml(config));
      if (!opts.undo) history = [...history.slice(-19), before];
      draft = cloneConfig(committed);
      message = { level: "ok", text: i18n.t(opts.undo ? "routing.reverted" : "routing.applied") };
      return true;
    } catch (e) {
      message = { level: "error", text: e instanceof Error ? e.message : String(e) };
    } finally {
      refresh++;
      applying = false;
    }
    return false;
  }

  async function undo(): Promise<void> {
    const prev = history.at(-1);
    if (!prev) return;
    if (await apply(prev, { undo: true })) history = history.slice(0, -1);
  }

  let simTask = $state<TaskKind>("coding");
  let refresh = $state(0);
  let revision = $state(-1);
  let ready = $state(false);
  let entries = $state<string[]>([]);
  let automatic = $state(false);
  let selected = $state("");
  let question = $state("");
  let answer = $state("");
  let chatError = $state("");
  let asking = $state(false);
  async function askTamma() {
    const request = question.trim();
    if (!request || asking) return;
    asking = true;
    answer = "";
    chatError = "";
    try {
      answer = await daemon.sendOrc(i18n.t("routing.askPrompt", { request })) ?? i18n.t("routing.sent");
    } catch (cause) {
      chatError = startFailureMessage(cause, i18n.t("chat.uncertain"));
    } finally {
      asking = false;
    }
  }
  let previewError = $state("");
  const providerEvent = $derived(daemon.state.dcb.slice().reverse().find(e => /^PROVIDER[._](ACCOUNT|AUTH|LOGIN|MODELS|FAILOVER)/.test(e.type))?.event_id);

  $effect(() => {
    if (daemon.connection.phase !== "connected") return;
    void providerEvent;
    let active = true;
    untrack(() => void daemon.loadStudio().then(() => { if (active) ready = true; }).catch(e => {
      if (active) message = {level:"error", text:String(e)};
    }));
    return () => { active = false; };
  });
  $effect(() => {
    if (!ready) return;
    const role = ROUTING_ROLE[simTask];
    void refresh;
    void providerEvent;
    let active = true;
    revision = -1;
    entries = [];
    selected = "";
    previewError = "";
    void (async () => {
      const order = obj(await daemon.call({op:"routing_order_get", role}));
      if (!active) return;
      revision = Number(order["revision"]);
      automatic = order["automatic"] === true;
      entries = arr(obj(order["chain"])["entries"]).map(obj).map(e => [e["instance_id"], e["model"]].filter(Boolean).join(" · "));
      if (!entries.length) return;
      const sim = obj(await daemon.call({op:"routing_simulate", role}));
      if (active) selected = String(obj(sim["selected"])["instance_id"] ?? i18n.t("routing.wait"));
    })().catch(e => {if (active) previewError = String(e);});
    return () => {active = false;};
  });

  const TASK_LABEL: Record<TaskKind, string> = {
    research: "Research",
    clarity: "Clarity check",
    planning: "Plan",
    testing: "Test plan",
    coding: "Implement",
    review: "Review",
    debug: "Debug",
    chat: "Chat (Tamma)",
    docs: "Docs",
  };
</script>

{#snippet sectionHead(title: string, hint: string, section: ConfigSection)}
  <div class="mb-3 flex items-start justify-between gap-3">
    <div>
      <h3 class="text-sm font-semibold">{title}</h3>
      <p class="text-xs text-muted">{hint}</p>
    </div>
    <button type="button" class="btn btn-sm btn-ghost" onclick={() => reset(section)} title="Reset this section to the preset default" data-testid="config-reset-{section}">
      <Icon name="rotateCcw" size={13} />Reset
    </button>
  </div>
{/snippet}

<div class="mx-auto flex {page === undefined ? 'max-w-6xl p-5' : 'max-w-5xl px-6 pb-6'} flex-col gap-4" data-testid="config-studio" data-page={page}>
  <!-- Toolbar -->
  <div class="flex flex-wrap items-center gap-2">
    <div class="inline-flex rounded-lg border border-line bg-surface p-0.5" role="tablist" aria-label="Editor mode" hidden={page !== undefined}>
      <button type="button" role="tab" aria-selected={mode === "simple"} class="flex h-7 items-center gap-1.5 rounded-md px-3 text-xs font-medium {mode === 'simple' ? 'bg-raised text-fg' : 'text-muted hover:text-fg'}" onclick={() => setMode("simple")} data-testid="config-mode-simple">
        <Icon name="sliders" size={14} />Simple Mode
      </button>
      <button type="button" role="tab" aria-selected={mode === "power"} class="flex h-7 items-center gap-1.5 rounded-md px-3 text-xs font-medium {mode === 'power' ? 'bg-raised text-fg' : 'text-muted hover:text-fg'}" onclick={() => setMode("power")} data-testid="config-mode-power">
        <Icon name="code" size={14} />Power TOML
      </button>
    </div>
    <span class="text-xs {dirty ? 'text-warn' : 'text-muted'}" data-testid="config-status">
      {dirty ? `${changes.length} unapplied change${changes.length === 1 ? "" : "s"}` : "All changes saved"}
    </span>
    <div class="ml-auto flex items-center gap-2">
      <button type="button" class="btn btn-sm" disabled={history.length === 0 || applying} onclick={() => void undo()} title="Re-apply the config before your last change" data-testid="config-undo">
        <Icon name="undo" size={13} />Undo
      </button>
      <button type="button" class="btn btn-sm" disabled={!dirty} onclick={() => (draft = cloneConfig(committed))} data-testid="config-discard">Discard</button>
      <button type="button" class="btn btn-sm btn-primary" disabled={!ready || revision < 0 || !dirty || issues.length > 0 || applying || (mode === "power" && tomlIssues.length > 0)} onclick={() => void apply(draft)} data-testid="config-apply">
        <Icon name="check" size={13} stroke={2.25} />{applying ? "Applying…" : "Apply"}
      </button>
    </div>
  </div>
  {#if message}
    <p class="rounded-lg px-3 py-2 text-xs {message.level === 'ok' ? 'bg-ok/10 text-ok' : 'bg-danger/10 text-danger'}" role={message.level === "ok" ? "status" : "alert"}>{message.text}</p>
  {/if}

  <!-- Presets -->
  {#if show("presets")}
  <div class="grid grid-cols-2 gap-2 xl:grid-cols-4" role="radiogroup" aria-label="Smart presets">
    {#each PRESET_IDS as id (id)}
      {@const selected = draft.preset === id}
      <button
        type="button"
        role="radio"
        aria-checked={selected}
        data-testid="config-preset-{id}"
        class="card flex flex-col items-start gap-1 p-3 text-left transition-colors hover:border-border {selected ? '!border-accent ring-1 ring-accent' : ''}"
        onclick={() => choosePreset(id)}
      >
        <span class="flex w-full items-center justify-between gap-2 text-[13px] font-semibold">
          {PRESET_META[id].label}
          {#if selected}<Icon name="checkCircle" size={16} class="text-faint" />{/if}
        </span>
        <span class="text-xs leading-snug text-muted">{PRESET_META[id].blurb}</span>
      </button>
    {/each}
  </div>
  {#if draft.preset === "custom"}
    <p class="-mt-2 text-xs text-muted">Custom — edited away from a preset. Pick a preset to start over.</p>
  {:else if presetDrift === 0}
    <p class="-mt-2 text-xs text-muted">Using the {PRESET_META[draft.preset].label} defaults.</p>
  {/if}
  {/if}

  <div class="grid gap-4 {editorPage && railPage ? 'lg:grid-cols-[minmax(0,1fr)_minmax(300px,380px)]' : ''}">
    <!-- Editor -->
    <div class="flex min-w-0 flex-col gap-4" hidden={!editorPage && !(issues.length > 0 && mode === "simple")}>
      {#if mode === "simple"}
        {#if show("approvals")}
        <section class="card p-4" aria-label="General">
          {@render sectionHead(page === undefined ? "General" : "Approvals", page === undefined ? "Autonomy and review gates." : "What always needs a person.", "general")}
          <!-- In Settings the autonomy level has one home: Agents → Autonomy. -->
          <label class="block" hidden={page !== undefined}>
            <span class="mb-1 flex items-center justify-between text-[13px]">Autonomy dial <span class="font-mono font-semibold tabular-nums">{draft.autonomy}</span></span>
            <input type="range" min="0" max="100" step="1" value={draft.autonomy} aria-label="Autonomy" data-testid="config-autonomy" class="w-full accent-[var(--color-accent)]" oninput={(e) => edit((c) => (c.autonomy = Number(e.currentTarget.value)))} />
          </label>
          <Toggle testId="config-human-on-breaking" label="Humans approve breaking changes" hint="A person is always asked about breaking changes, whatever the autonomy level." checked={draft.review.humanOnBreaking} onchange={(v) => edit((c) => (c.review.humanOnBreaking = v))} />
          <div class="flex items-center justify-between gap-4 py-1.5">
            <span class="text-[13px]">Required review approvals</span>
            <div class="flex items-center gap-1">
              <button type="button" class="icon-btn !h-7 !w-7" aria-label="Fewer approvals" data-testid="config-approvals-fewer" disabled={draft.review.minApprovals <= 0} onclick={() => edit((c) => (c.review.minApprovals -= 1))}><Icon name="arrowDown" size={14} /></button>
              <span class="w-6 text-center font-mono tabular-nums" aria-live="polite">{draft.review.minApprovals}</span>
              <button type="button" class="icon-btn !h-7 !w-7" aria-label="More approvals" data-testid="config-approvals-more" disabled={draft.review.minApprovals >= 3} onclick={() => edit((c) => (c.review.minApprovals += 1))}><Icon name="arrowUp" size={14} /></button>
            </div>
          </div>
        </section>
        {/if}

        {#if show("fallback")}
        <section class="card p-4" aria-label="Model switching">
          {@render sectionHead("Model switching", i18n.t("routing.switchingScope"), "switching")}
          <Toggle testId="config-switch-within-tier" label="Switch only between compatible models" hint="When switching providers, use models in the same group." checked={draft.switching.autoWithinTier} onchange={(v) => edit((c) => (c.switching.autoWithinTier = v))} />
          <Toggle testId="config-return-on-recovery" label={i18n.t("routing.return")} hint="" checked={draft.switching.autoReturnOnRecovery} onchange={(v) => edit((c) => (c.switching.autoReturnOnRecovery = v))} />
          <label class="mt-1 block">
            <span class="mb-1 flex items-center justify-between text-[13px]">{i18n.t("routing.threshold")} <span class="font-mono font-semibold tabular-nums">{draft.switching.failoverAtPct}%</span></span>
            <input type="range" min="50" max="100" step="1" value={draft.switching.failoverAtPct} aria-label={i18n.t("routing.threshold")} data-testid="config-failover-at" class="w-full accent-[var(--color-accent)]" oninput={(e) => edit((c) => (c.switching.failoverAtPct = Number(e.currentTarget.value)))} />
          </label>
        </section>
        {/if}

        {#if page === undefined}
        <AgentsMessagingSection />

        <section class="card p-4" aria-label="Desktop app">
          <h3 class="mb-2 text-sm font-semibold">Desktop app</h3>
          <Toggle testId="config-auto-open" label="Auto-open the right pane" hint="On new decisions, previews and simulators (never in focus mode)." checked={ui.autoOpen} onchange={(v) => ui.setAutoOpen(v)} />
        </section>
        {/if}
      {:else}
        <section class="card flex min-h-[28rem] flex-col p-0" aria-label="Power TOML">
          <div class="flex items-center gap-2 border-b border-line px-4 py-2 text-xs text-muted">
            <Icon name="code" size={14} />desktop layer · two-way synced with Simple Mode
            <button type="button" class="btn btn-sm btn-ghost ml-auto" onclick={syncToml} data-testid="config-toml-regenerate"><Icon name="refresh" size={13} />Re-generate</button>
          </div>
          <textarea {...plainText}
            class="min-h-[22rem] flex-1 resize-y bg-bg p-4 font-mono text-xs leading-relaxed outline-none"
            aria-label="Config TOML"
            data-testid="config-toml"
            aria-invalid={tomlIssues.length > 0}
            value={tomlText}
            oninput={(e) => onToml(e.currentTarget.value)}
          ></textarea>
          <div class="border-t border-line px-4 py-2 text-xs" aria-live="polite">
            {#if tomlIssues.length === 0}
              <span class="flex items-center gap-1.5 text-ok"><Icon name="checkCircle" size={14} />Valid TOML · schema OK</span>
            {:else}
              <ul class="space-y-0.5 text-danger" data-testid="toml-issues">
                {#each tomlIssues as issue, i (i)}
                  <li class="flex gap-2"><span class="font-mono text-faint">{issue.line ? `L${issue.line}` : "—"}</span>{issue.message}</li>
                {/each}
              </ul>
            {/if}
          </div>
        </section>
      {/if}

      {#if issues.length > 0 && mode === "simple"}
        <ul class="card space-y-1 border-danger/40 p-3 text-xs text-danger" role="alert">
          {#each issues as issue, i (i)}
            <li><span class="font-mono">{issue.path}</span> — {issue.message}</li>
          {/each}
        </ul>
      {/if}
    </div>

    <!-- Side rail -->
    <div class="flex min-w-0 flex-col gap-4" hidden={!railPage}>
      {#if show("fallback")}
      <section class="card p-4" aria-label="Simulate routing" data-testid="simulate-routing">
        <div class="mb-3 flex items-center gap-2">
          <Icon name="play" size={15} class="text-faint" />
          <h3 class="text-sm font-semibold">{i18n.t("routing.order")}</h3>
          <span class="chip ml-auto text-2xs text-muted">dry run · live</span>
        </div>
        <label class="mb-2 flex items-center gap-2 text-xs">
          <span class="w-12 text-muted">Task</span>
          <select class="field !h-7" aria-label="Simulated task" data-testid="config-sim-task" bind:value={simTask}>
            {#each TASK_KINDS as k (k)}
              <option value={k}>{TASK_LABEL[k]}</option>
            {/each}
          </select>
        </label>
        <p class="text-xs text-muted">{automatic ? i18n.t("routing.automatic") : i18n.t("routing.saved")}</p>
        <ol class="mt-1.5 list-decimal space-y-1 ps-5 text-[13px]">
          {#each entries as entry, i (i)}
            <li>{entry}</li>
          {:else}
            <li>{i18n.t("routing.empty")}</li>
          {/each}
        </ol>
        {#if selected}<p class="mt-2 border-t border-line pt-2 text-xs" data-testid="sim-result">{i18n.t("routing.next", {name:selected})}</p>{/if}
        {#if previewError}<p class="mt-2 text-xs text-danger" role="alert">{previewError}</p>{/if}
      </section>
      {/if}

      {#if show("assistant")}

      <form class="card flex flex-col gap-2 p-4" onsubmit={(event) => { event.preventDefault(); void askTamma(); }}>
        <label class="block text-sm font-semibold" for="settings-question">{i18n.t("routing.ask")}</label>
        <textarea {...plainText} id="settings-question" data-testid="config-ask-input" class="field min-h-16" bind:value={question} placeholder={i18n.t("routing.askHint")}></textarea>
        <button type="submit" class="btn btn-sm self-end" disabled={asking || !question.trim() || !daemon.chatProjectId} data-testid="config-ask-submit">
          {i18n.t(asking ? "routing.asking" : "routing.ask")}
        </button>
        {#if answer}<p class="whitespace-pre-wrap text-sm" role="status">{answer}</p>{/if}
        {#if chatError}<p class="text-sm text-danger" role="alert">{chatError}</p>{/if}
      </form>
      {/if}

      {#if show("layers")}
      <ConfigLayersPanel toml={mode === "power" ? tomlText : toToml(draft)} />
      {/if}

      {#if show("presets")}
      <section class="card p-4" aria-label="Pending changes">
        <h3 class="mb-2 text-sm font-semibold">Unsaved changes</h3>
        {#if changes.length === 0}
          <p class="text-xs text-muted">Nothing to apply. Layers: Built-in → ~/.tamma → .tamma → <span class="text-fg">desktop (this)</span>.</p>
        {:else}
          <ul class="space-y-1 font-mono text-2xs">
            {#each changes as c (c.path)}
              <li><span class="text-muted">{c.path}:</span> <span class="text-danger">{c.before}</span> → <span class="text-ok">{c.after}</span></li>
            {/each}
          </ul>
        {/if}
      </section>
      {/if}
    </div>
  </div>
</div>
