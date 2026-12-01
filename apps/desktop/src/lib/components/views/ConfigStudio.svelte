<script lang="ts">
  import { startFailureMessage } from "../../ipc/transport";
  import {
    PRESET_IDS,
    PRESET_META,
    ROLES,
    TASK_KINDS,
    TASK_ROLE,
    eligibleForRole,

    cloneConfig,
    diffConfig,
    fromToml,
    markCustom,
    modelLabel,
    presetConfig,
    providerOf,
    resetSection,

    toToml,
    validateConfig,
    type ConfigIssue,
    type ConfigSection,
    type PresetId,
    type Role,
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
  type StudioPage = "presets" | "approvals" | "fallback" | "task-models" | "roles" | "file" | "layers" | "assistant";
  let { page = undefined }: { page?: StudioPage } = $props();
  const show = (...pages: StudioPage[]): boolean => page === undefined || pages.includes(page);
  const editorPage = $derived(show("approvals", "fallback", "task-models", "roles", "file"));
  const railPage = $derived(show("presets", "fallback", "task-models", "layers", "assistant"));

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
  const models = $derived([...new Set(daemon.choices.map(c => c.key))].map((id) => ({ id, label: modelLabel(id) })));
  const accountIds = $derived([...new Set(daemon.choices.map(c => c.instance_id))]);
  function choiceLabel(key: string): string {
    const c = daemon.choices.find(choice => choice.key === key);
    return c?.accountLabel ? `${c.accountLabel} · ${c.model || i18n.t("accountModel.auto")}` : modelLabel(key);
  }
  const roleEntries = $derived([...new Set(models.map((m) => providerOf(m.id)))].concat(models.filter(m => !m.id.endsWith("#default")).map((m) => m.id)));
  const addRole = (role: Role, list: "allow" | "deny", entry: string) =>
    entry && edit((c) => c.roles[role][list].includes(entry) || c.roles[role][list].push(entry));
  const removeRole = (role: Role, list: "allow" | "deny", entry: string) =>
    edit((c) => (c.roles[role][list] = c.roles[role][list].filter((e) => e !== entry)));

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
      <button type="button" class="btn btn-sm btn-primary" disabled={!ready || revision < 0 || !dirty || issues.length > 0 || applying || (mode === "power" && tomlIssues.length > 0)} onclick={() => void apply(draft)}>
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
          {@render sectionHead(page === undefined ? "General" : "Approvals", page === undefined ? "Autonomy and review gates." : "What always needs a person.", "general")}
          <!-- In Settings the autonomy level has one home: Agents → Autonomy. -->
          <label class="block" hidden={page !== undefined}>
            <span class="mb-1 flex items-center justify-between text-[13px]">Autonomy dial <span class="font-mono font-semibold tabular-nums">{draft.autonomy}</span></span>
            <input type="range" min="0" max="100" step="1" value={draft.autonomy} aria-label="Autonomy" class="w-full accent-[var(--color-accent)]" oninput={(e) => edit((c) => (c.autonomy = Number(e.currentTarget.value)))} />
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
          {@render sectionHead("Model switching", i18n.t("routing.switchingScope"), "switching")}
          <Toggle label="Switch only between compatible models" hint="When switching providers, use models in the same group." checked={draft.switching.autoWithinTier} onchange={(v) => edit((c) => (c.switching.autoWithinTier = v))} />
          <Toggle label={i18n.t("routing.return")} hint="" checked={draft.switching.autoReturnOnRecovery} onchange={(v) => edit((c) => (c.switching.autoReturnOnRecovery = v))} />
          <label class="mt-1 block">
            <span class="mb-1 flex items-center justify-between text-[13px]">{i18n.t("routing.threshold")} <span class="font-mono font-semibold tabular-nums">{draft.switching.failoverAtPct}%</span></span>
            <input type="range" min="50" max="100" step="1" value={draft.switching.failoverAtPct} aria-label={i18n.t("routing.threshold")} class="w-full accent-[var(--color-accent)]" oninput={(e) => edit((c) => (c.switching.failoverAtPct = Number(e.currentTarget.value)))} />
          </label>
        </section>
        {/if}

        {#if show("task-models")}
        <section class="card p-4" aria-label="Per-task model priority">
          {@render sectionHead("Per-task model priority", "Try available models in this order.", "tasks")}
          <div class="flex flex-col divide-y divide-line">
            {#each TASK_KINDS as kind (kind)}
              <div class="flex flex-wrap items-center gap-1.5 py-2.5" data-testid="priority-{kind}">
                <span class="w-24 shrink-0 text-xs font-medium text-muted">{TASK_LABEL[kind]}</span>
                {#each draft.tasks[kind] as model, i (model)}
                  <span class="chip gap-0.5 bg-surface-2 pr-0.5">
                    <span class="mr-0.5 font-mono text-2xs text-faint">{i + 1}</span>{choiceLabel(model)}
                    <button type="button" class="rounded p-0.5 text-muted hover:bg-raised hover:text-fg disabled:opacity-30" aria-label="Move {modelLabel(model)} earlier for {kind}" disabled={i === 0} onclick={() => move(kind, i, -1)}><Icon name="chevronUp" size={12} /></button>
                    <button type="button" class="rounded p-0.5 text-muted hover:bg-raised hover:text-fg disabled:opacity-30" aria-label="Move {modelLabel(model)} later for {kind}" disabled={i === draft.tasks[kind].length - 1} onclick={() => move(kind, i, 1)}><Icon name="chevronDown" size={12} /></button>
                    <button type="button" class="rounded p-0.5 text-muted hover:bg-raised hover:text-danger" aria-label="Remove {modelLabel(model)} from {kind}" onclick={() => removeModel(kind, model)}><Icon name="x" size={12} /></button>
                  </span>
                {/each}
                <select class="field !h-6 !w-auto !px-1.5 text-xs" aria-label="Add model to {kind}" value="" onchange={(e) => { addModel(kind, e.currentTarget.value); e.currentTarget.value = ""; }}>
                  <option value="">＋ Add</option>
                  {#each accountIds as id (id)}
                    {@const choices = daemon.choices.filter(c => c.instance_id === id && !draft.tasks[kind].includes(c.key) && !eligibleForRole(draft, TASK_ROLE[kind], c.key, c))}
                    {#if choices.length}
                      <optgroup label={choices[0]?.accountLabel ?? id}>
                        {#each choices as c (c.key)}
                          <option value={c.key}>{choiceLabel(c.key)}</option>
                        {/each}
                      </optgroup>
                    {/if}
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
                <span class="pt-1 text-xs font-medium text-muted capitalize">{role}</span>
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
            class="min-h-[22rem] flex-1 resize-y bg-bg p-4 font-mono text-xs leading-relaxed outline-none"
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
          <h3 class="text-sm font-semibold">{i18n.t("routing.order")}</h3>
          <span class="chip ml-auto text-2xs text-muted">dry run · live</span>
        </div>
        <label class="mb-2 flex items-center gap-2 text-xs">
          <span class="w-12 text-muted">Task</span>
          <select class="field !h-7" aria-label="Simulated task" bind:value={simTask}>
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
        <textarea id="settings-question" class="field min-h-16" bind:value={question} placeholder={i18n.t("routing.askHint")}></textarea>
        <button type="submit" class="btn btn-sm self-end" disabled={asking || !question.trim() || !daemon.chatProjectId}>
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
