<!--
  Config Studio (D9-4 AC3/AC5). Simple Mode edits everything visually; Power
  Mode is a two-way TOML projection with inline, line-numbered validation.
  Edits are a local draft until Apply commits them through the daemon (one
  `CONFIG.CHANGE.APPLIED` event live); the committed config always comes back
  from the daemon's event stream.
-->
<script lang="ts">
  import { untrack } from "svelte";
  import {
    PRESET_IDS,
    PRESET_META,
    ROLES,
    TASK_KINDS,
    TASK_ROLE,
    cloneConfig,
    diffConfig,
    fromToml,
    markCustom,
    modelLabel,
    presetConfig,
    providerOf,
    resetSection,
    simulateRouting,
    toToml,
    validateConfig,
    type ConfigIssue,
    type ConfigSection,
    type PresetId,
    type Role,
    type StudioConfig,
    type TaskKind,
  } from "../../config/studio";
  import type { ConfigProposal } from "../../ipc/types";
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
  type StudioPage = "presets" | "approvals" | "fallback" | "task-models" | "roles" | "file" | "layers" | "assistant";
  let { page = undefined }: { page?: StudioPage } = $props();
  const show = (...pages: StudioPage[]): boolean => page === undefined || pages.includes(page);
  const editorPage = $derived(show("approvals", "fallback", "task-models", "roles", "file"));
  const railPage = $derived(show("presets", "fallback", "task-models", "layers", "assistant"));

  const committed = $derived(daemon.state.config);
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
    if (wasClean) draft = cloneConfig(committed);
  });

  const issues = $derived(validateConfig(draft));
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
    draft = presetConfig(id);
    message = null;
    if (mode === "power") syncToml();
  }

  function reset(section: ConfigSection): void {
    draft = resetSection(draft, section);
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

  async function apply(config: StudioConfig, summary: string, opts: { undo?: boolean } = {}): Promise<boolean> {
    applying = true;
    message = null;
    const before = cloneConfig(committed);
    try {
      const r = await daemon.applyConfig(cloneConfig(config), summary);
      if (r.state === "committed") {
        if (!opts.undo) history = [...history.slice(-19), before];
        draft = cloneConfig(config);
        message = { level: "ok", text: opts.undo ? "Reverted to the previous config." : "Applied — new runs pick it up at their next policy read." };
        return true;
      }
      message = { level: "error", text: r.reason ?? `not applied (${r.state})` };
    } catch (e) {
      message = { level: "error", text: e instanceof Error ? e.message : String(e) };
    } finally {
      applying = false;
    }
    return false;
  }

  async function undo(): Promise<void> {
    const prev = history.at(-1);
    if (!prev) return;
    if (await apply(prev, "Undo last Config Studio change", { undo: true })) history = history.slice(0, -1);
  }

  // -- task priority & role chips ------------------------------------------
  function move(kind: TaskKind, i: number, dir: -1 | 1): void {
    edit((c) => {
      const list = c.tasks[kind];
      const j = i + dir;
      const a = list[i];
      const b = list[j];
      if (a === undefined || b === undefined) return;
      list[i] = b;
      list[j] = a;
    });
  }
  const removeModel = (kind: TaskKind, model: string) => edit((c) => (c.tasks[kind] = c.tasks[kind].filter((m) => m !== model)));
  const addModel = (kind: TaskKind, model: string) => model && edit((c) => c.tasks[kind].includes(model) || c.tasks[kind].push(model));
  const models = $derived([...new Set(daemon.state.accounts.flatMap((account) => account.models))].map((id) => ({ id, label: modelLabel(id) })));
  const roleEntries = $derived([...new Set(models.map((m) => providerOf(m.id)))].concat(models.map((m) => m.id)));
  const addRole = (role: Role, list: "allow" | "deny", entry: string) =>
    entry && edit((c) => c.roles[role][list].includes(entry) || c.roles[role][list].push(entry));
  const removeRole = (role: Role, list: "allow" | "deny", entry: string) =>
    edit((c) => (c.roles[role][list] = c.roles[role][list].filter((e) => e !== entry)));

  // -- simulate routing -----------------------------------------------------
  let simTask = $state<TaskKind>("coding");
  let simExhausted = $state<string[]>([]);
  const sim = $derived(simulateRouting(draft, daemon.state.accounts, daemon.state.tiers, { task: simTask, exhausted: simExhausted }));
  const accountName = (id: string | null) => {
    const a = daemon.state.accounts.find((x) => x.id === id);
    return a ? `${a.provider} ${a.account}` : (id ?? "—");
  };
  function toggleExhausted(id: string): void {
    simExhausted = simExhausted.includes(id) ? simExhausted.filter((x) => x !== id) : [...simExhausted, id];
  }

  // -- ask orc ----------------------------------------------------------------
  let prompt = $state("");
  let asking = $state(false);
  let dismissed = $state<string[]>([]);
  const proposals = $derived(daemon.pendingProposals.filter((p) => !dismissed.includes(p.id)).slice().reverse());

  async function askOrc(): Promise<void> {
    const text = prompt.trim();
    if (!text) return;
    asking = true;
    message = null;
    try {
      const r = await daemon.askOrcToConfigure(text);
      if (r.state === "committed") prompt = "";
      else message = { level: "error", text: r.reason ?? "Tamma did not receive the request" };
    } catch (e) {
      message = { level: "error", text: e instanceof Error ? e.message : String(e) };
    } finally {
      asking = false;
    }
  }

  async function applyProposal(p: ConfigProposal): Promise<void> {
    if (await apply(p.config, `Tamma: ${p.prompt}`.slice(0, 200))) dismissed = [...dismissed, p.id];
  }

  const TASK_LABEL: Record<TaskKind, string> = { planning: "Planning", coding: "Coding", review: "Review", testing: "Testing", docs: "Docs" };
</script>

{#snippet sectionHead(title: string, hint: string, section: ConfigSection)}
  <div class="mb-3 flex items-start justify-between gap-3">
    <div>
      <h3 class="text-sm font-semibold">{title}</h3>
      <p class="text-xs text-muted">{hint}</p>
    </div>
    <button type="button" class="btn btn-sm btn-ghost" onclick={() => reset(section)} title="Reset this section to the preset default">
      <Icon name="rotateCcw" size={13} />Reset
    </button>
  </div>
{/snippet}

<div class="mx-auto flex {page === undefined ? 'max-w-6xl p-5' : 'max-w-5xl px-6 pb-6'} flex-col gap-4" data-testid="config-studio" data-page={page}>
  <!-- Toolbar -->
  <div class="flex flex-wrap items-center gap-2">
    <div class="inline-flex rounded-lg border border-line bg-surface p-0.5" role="tablist" aria-label="Editor mode" hidden={page !== undefined}>
      <button type="button" role="tab" aria-selected={mode === "simple"} class="flex h-7 items-center gap-1.5 rounded-md px-3 text-xs font-medium {mode === 'simple' ? 'bg-raised text-fg' : 'text-muted hover:text-fg'}" onclick={() => setMode("simple")}>
        <Icon name="sliders" size={14} />Simple Mode
      </button>
      <button type="button" role="tab" aria-selected={mode === "power"} class="flex h-7 items-center gap-1.5 rounded-md px-3 text-xs font-medium {mode === 'power' ? 'bg-raised text-fg' : 'text-muted hover:text-fg'}" onclick={() => setMode("power")}>
        <Icon name="code" size={14} />Power TOML
      </button>
    </div>
    <span class="text-xs {dirty ? 'text-warn' : 'text-muted'}" data-testid="config-status">
      {dirty ? `${changes.length} unapplied change${changes.length === 1 ? "" : "s"}` : "All changes saved"}
    </span>
    <div class="ml-auto flex items-center gap-2">
      <button type="button" class="btn btn-sm" disabled={history.length === 0 || applying} onclick={() => void undo()} title="Re-apply the config before your last change">
        <Icon name="undo" size={13} />Undo
      </button>
      <button type="button" class="btn btn-sm" disabled={!dirty} onclick={() => (draft = cloneConfig(committed))}>Discard</button>
      <button type="button" class="btn btn-sm btn-primary" disabled={!dirty || issues.length > 0 || applying || (mode === "power" && tomlIssues.length > 0)} onclick={() => void apply(draft, draft.preset === "custom" ? "Custom Config Studio change" : `Preset ${PRESET_META[draft.preset].label}`)}>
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
          {@render sectionHead("General", "Autonomy and review gates.", "general")}
          <label class="block">
            <span class="mb-1 flex items-center justify-between text-[13px]">Autonomy dial <span class="font-mono font-semibold tabular-nums">{draft.autonomy}</span></span>
            <input type="range" min="70" max="100" step="1" value={draft.autonomy} aria-label="Autonomy" class="w-full accent-[var(--color-accent)]" oninput={(e) => edit((c) => (c.autonomy = Number(e.currentTarget.value)))} />
          </label>
          <Toggle label="Humans approve breaking changes" hint="A person is always asked about breaking changes, whatever the autonomy level." checked={draft.review.humanOnBreaking} onchange={(v) => edit((c) => (c.review.humanOnBreaking = v))} />
          <div class="flex items-center justify-between gap-4 py-1.5">
            <span class="text-[13px]">Required review approvals</span>
            <div class="flex items-center gap-1">
              <button type="button" class="icon-btn !h-7 !w-7" aria-label="Fewer approvals" disabled={draft.review.minApprovals <= 0} onclick={() => edit((c) => (c.review.minApprovals -= 1))}><Icon name="arrowDown" size={14} /></button>
              <span class="w-6 text-center font-mono tabular-nums" aria-live="polite">{draft.review.minApprovals}</span>
              <button type="button" class="icon-btn !h-7 !w-7" aria-label="More approvals" disabled={draft.review.minApprovals >= 3} onclick={() => edit((c) => (c.review.minApprovals += 1))}><Icon name="arrowUp" size={14} /></button>
            </div>
          </div>
        </section>
        {/if}

        {#if show("fallback")}
        <section class="card p-4" aria-label="Model switching">
          {@render sectionHead("Model switching", "These settings apply across companies and to paid API keys. Accounts from the same company switch only when the active subscription reaches its limit.", "switching")}
          <Toggle label="Stay within the tier first" hint="Try similar models on the same account before moving to the next choice." checked={draft.switching.autoWithinTier} onchange={(v) => edit((c) => (c.switching.autoWithinTier = v))} />
          <Toggle label="Switch back on recovery" hint="Return to your preferred account when it recovers." checked={draft.switching.autoReturnOnRecovery} onchange={(v) => edit((c) => (c.switching.autoReturnOnRecovery = v))} />
          <label class="mt-1 block">
            <span class="mb-1 flex items-center justify-between text-[13px]">Fail over at <span class="font-mono font-semibold tabular-nums">{draft.switching.failoverAtPct}%</span></span>
            <input type="range" min="50" max="100" step="1" value={draft.switching.failoverAtPct} aria-label="Failover threshold" class="w-full accent-[var(--color-accent)]" oninput={(e) => edit((c) => (c.switching.failoverAtPct = Number(e.currentTarget.value)))} />
          </label>
        </section>
        {/if}

        {#if show("task-models")}
        <section class="card p-4" aria-label="Per-task model priority">
          {@render sectionHead("Per-task model priority", "Tried in order: Tamma uses the first model that is allowed and available.", "tasks")}
          <div class="flex flex-col divide-y divide-line">
            {#each TASK_KINDS as kind (kind)}
              <div class="flex flex-wrap items-center gap-1.5 py-2.5" data-testid="priority-{kind}">
                <span class="w-20 shrink-0 text-xs font-medium text-muted">{TASK_LABEL[kind]}</span>
                {#each draft.tasks[kind] as model, i (model)}
                  <span class="chip gap-0.5 bg-surface-2 pr-0.5">
                    <span class="mr-0.5 font-mono text-2xs text-faint">{i + 1}</span>{modelLabel(model)}
                    <button type="button" class="rounded p-0.5 text-muted hover:bg-raised hover:text-fg disabled:opacity-30" aria-label="Move {modelLabel(model)} earlier for {kind}" disabled={i === 0} onclick={() => move(kind, i, -1)}><Icon name="chevronUp" size={12} /></button>
                    <button type="button" class="rounded p-0.5 text-muted hover:bg-raised hover:text-fg disabled:opacity-30" aria-label="Move {modelLabel(model)} later for {kind}" disabled={i === draft.tasks[kind].length - 1} onclick={() => move(kind, i, 1)}><Icon name="chevronDown" size={12} /></button>
                    <button type="button" class="rounded p-0.5 text-muted hover:bg-raised hover:text-danger" aria-label="Remove {modelLabel(model)} from {kind}" onclick={() => removeModel(kind, model)}><Icon name="x" size={12} /></button>
                  </span>
                {/each}
                <select class="field !h-6 !w-auto !px-1.5 text-xs" aria-label="Add model to {kind}" value="" onchange={(e) => { addModel(kind, e.currentTarget.value); e.currentTarget.value = ""; }}>
                  <option value="">＋ Add</option>
                  {#each models.filter((m) => !draft.tasks[kind].includes(m.id)) as m (m.id)}
                    <option value={m.id}>{m.label}</option>
                  {/each}
                </select>
              </div>
            {/each}
          </div>
        </section>
        {/if}

        {#if show("roles")}
        <section class="card p-4" aria-label="Role policy">
          {@render sectionHead("Role allow / deny", "Chips name a provider (all its models) or one model.", "roles")}
          <div class="flex flex-col divide-y divide-line">
            {#each ROLES as role (role)}
              <div class="grid grid-cols-[5rem_1fr] items-start gap-2 py-2.5" data-testid="role-{role}">
                <span class="pt-1 text-xs font-medium text-muted capitalize">{role === "orc" ? "lead" : role}</span>
                <div class="flex flex-col gap-1.5">
                  {#each ["allow", "deny"] as const as list (list)}
                    <div class="flex flex-wrap items-center gap-1.5">
                      <span class="w-9 text-2xs {list === 'allow' ? 'text-ok' : 'text-danger'}">{list}</span>
                      {#each draft.roles[role][list] as entry (entry)}
                        <button type="button" class="chip {list === 'allow' ? 'border-ok/40 bg-ok/10 text-ok' : 'border-danger/40 bg-danger/10 text-danger'} hover:line-through" aria-label="Remove {entry} from {role} {list}" onclick={() => removeRole(role, list, entry)}>
                          {entry.includes("/") ? modelLabel(entry) : entry}<Icon name="x" size={11} />
                        </button>
                      {/each}
                      <select class="field !h-6 !w-auto !px-1.5 text-xs" aria-label="Add to {role} {list}" value="" onchange={(e) => { addRole(role, list, e.currentTarget.value); e.currentTarget.value = ""; }}>
                        <option value="">＋</option>
                        {#each roleEntries.filter((x) => !draft.roles[role][list].includes(x)) as x (x)}
                          <option value={x}>{x.includes("/") ? modelLabel(x) : `${x} (all)`}</option>
                        {/each}
                      </select>
                    </div>
                  {/each}
                </div>
              </div>
            {/each}
          </div>
        </section>
        {/if}

        {#if page === undefined}
        <AgentsMessagingSection />

        <section class="card p-4" aria-label="Desktop app">
          <h3 class="mb-2 text-sm font-semibold">Desktop app</h3>
          <Toggle label="Auto-open the right pane" hint="On new decisions, previews and simulators (never in focus mode)." checked={ui.autoOpen} onchange={(v) => ui.setAutoOpen(v)} />
        </section>
        {/if}
      {:else}
        <section class="card flex min-h-[28rem] flex-col p-0" aria-label="Power TOML">
          <div class="flex items-center gap-2 border-b border-line px-4 py-2 text-xs text-muted">
            <Icon name="code" size={14} />desktop layer · two-way synced with Simple Mode
            <button type="button" class="btn btn-sm btn-ghost ml-auto" onclick={syncToml}><Icon name="refresh" size={13} />Re-generate</button>
          </div>
          <textarea
            class="min-h-[22rem] flex-1 resize-y bg-bg p-4 font-mono text-xs leading-relaxed -outline-offset-2"
            spellcheck="false"
            aria-label="Config TOML"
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
      {#if show("fallback", "task-models")}
      <section class="card p-4" aria-label="Simulate routing" data-testid="simulate-routing">
        <div class="mb-3 flex items-center gap-2">
          <Icon name="play" size={15} class="text-faint" />
          <h3 class="text-sm font-semibold">Simulate Routing</h3>
          <span class="chip ml-auto text-2xs text-muted">dry run · live</span>
        </div>
        <label class="mb-2 flex items-center gap-2 text-xs">
          <span class="w-12 text-muted">Task</span>
          <select class="field !h-7" aria-label="Simulated task" bind:value={simTask}>
            {#each TASK_KINDS as k (k)}
              <option value={k}>{TASK_LABEL[k]} · {TASK_ROLE[k]}</option>
            {/each}
          </select>
        </label>
        <p class="mb-1.5 text-xs text-muted">What if these hit 100%?</p>
        <div class="mb-3 flex flex-wrap gap-1.5">
          {#each daemon.state.accounts as a (a.id)}
            <button type="button" class="chip {simExhausted.includes(a.id) ? 'border-danger/50 bg-danger/10 text-danger' : 'hover:bg-surface-2'}" aria-pressed={simExhausted.includes(a.id)} onclick={() => toggleExhausted(a.id)}>
              {#if simExhausted.includes(a.id)}<Icon name="zap" size={11} />{/if}{a.provider} {a.account}
            </button>
          {:else}
            <span class="text-xs text-muted">No provider accounts reported yet.</span>
          {/each}
        </div>
        <ol class="space-y-1">
          {#each sim.steps as step, i (i)}
            <li class="flex items-start gap-2 rounded-md px-2 py-1.5 text-xs {step.outcome === 'selected' ? 'bg-ok/10' : ''}">
              <Icon name={step.outcome === "selected" ? "checkCircle" : "slash"} size={14} class="mt-px {step.outcome === 'selected' ? 'text-ok' : 'text-faint'}" />
              <span class="min-w-0 flex-1">
                <span class="font-medium {step.outcome === 'selected' ? '' : 'text-muted'}">{modelLabel(step.model)}</span>
                {#if step.account}<span class="text-muted"> · {accountName(step.account)}</span>{/if}
                {#if step.viaTier}<span class="chip ml-1 !h-4 !px-1 text-2xs text-muted">tier</span>{/if}
                <span class="block text-2xs text-muted">{step.reason}</span>
              </span>
            </li>
          {/each}
        </ol>
        <div class="mt-2 border-t border-line pt-2 text-xs" data-testid="sim-result">
          {#if sim.selected}
            <p><span class="text-muted">Routes to</span> <strong>{modelLabel(sim.selected.model)}</strong> on {accountName(sim.selected.account)}</p>
          {:else}
            <p class="text-danger">No eligible model is available — the task would wait or escalate.</p>
          {/if}
          {#if sim.switchBack}<p class="mt-1 flex items-start gap-1.5 text-accent"><Icon name="swap" size={13} class="mt-px" />{sim.switchBack}</p>{/if}
        </div>
      </section>
      {/if}

      {#if show("assistant")}
      <section class="card p-4" aria-label="Ask Tamma to configure">
        <div class="mb-2 flex items-center gap-2">
          <Icon name="sparkles" size={15} class="text-steer" />
          <h3 class="text-sm font-semibold">Ask Tamma to configure</h3>
        </div>
        <form
          class="flex flex-col gap-2"
          onsubmit={(e) => {
            e.preventDefault();
            void askOrc();
          }}
        >
          <textarea class="field !h-16 resize-none py-2" placeholder="e.g. use astra 6.2 instead of sol and never assign coding to glm" aria-label="Describe the config change" bind:value={prompt}></textarea>
          <button type="submit" class="btn btn-sm self-end" disabled={!prompt.trim() || asking}><Icon name="send" size={13} />{asking ? "Asking…" : "Ask Tamma"}</button>
        </form>
        {#each proposals as p (p.id)}
          <article class="mt-3 rounded-lg border border-steer/40 bg-steer/5 p-3 text-xs" data-testid="config-proposal">
            <p class="font-medium">{p.summary}</p>
            <p class="mt-0.5 text-muted">“{p.prompt}”</p>
            {#if p.changes.length}
              <ul class="mt-2 space-y-1 font-mono text-2xs">
                {#each p.changes as c (c.path)}
                  <li class="rounded bg-bg px-2 py-1">
                    <span class="text-muted">{c.path}</span>
                    <span class="block text-danger line-through decoration-danger/50">{c.before}</span>
                    <span class="block text-ok">{c.after}</span>
                  </li>
                {/each}
              </ul>
            {/if}
            {#if p.notUnderstood.length}<p class="mt-2 text-warn">Not understood: {p.notUnderstood.join("; ")}</p>{/if}
            <div class="mt-2 flex justify-end gap-1.5">
              <button type="button" class="btn btn-sm btn-ghost" onclick={() => (dismissed = [...dismissed, p.id])}>Dismiss</button>
              <button type="button" class="btn btn-sm" disabled={p.changes.length === 0} onclick={() => (draft = cloneConfig(p.config))}>Edit first</button>
              <button type="button" class="btn btn-sm btn-primary" disabled={p.changes.length === 0 || applying} onclick={() => void applyProposal(p)}>Apply</button>
            </div>
          </article>
        {/each}
      </section>
      {/if}

      {#if show("layers")}
      <ConfigLayersPanel toml={tomlText || toToml(draft)} />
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
