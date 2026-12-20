<!--
  Settings → AI accounts → Roles. One card per kind of work, each an ordered list of accounts
  and models. The first one that can take the work does it; the next takes over when it runs
  out of quota, is signed out or keeps failing. Reorder by dragging or with the arrow keys
  (Home / End jump to the ends). Each entry's model is changed in place with its own picker;
  "Add account or model" asks for the account, then its model. Every model carries its cost
  mark ($ / $$ / $$$, see `usage/costMark.ts`). Each role shows what Tamma suggests for it
  (from the signed-in accounts and the models they list): "Use" puts it in the role's list, to
  save like any other change; "Use all suggestions" saves them for the roles with no ranking
  yet, never touching a saved one. A role's allow / deny rules
  are edited here too ("Edit rules"), and saved with its list to every step of the role.
-->
<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import { modelChoices, type ModelChoice } from "../../config/settings-routing";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { SettingsEntry } from "../../ipc/daemon-ops";
  import {
    accountChoices,
    accountName,
    changedRoles,
    choiceFor,
    defaultModelOffered,
    deniedByRules,
    effectiveEntries,
    entryKey,
    entryLabel,
    hasSuggestions,
    modelOptions,
    moveEntry,
    parseRolesView,
    reorderByKey,
    roleHelpKey,
    roleNameKey,
    setEntryModel,
    suggestedRankings,
    suggestionFor,
    type RoleRules,
    type RolesView,
    type RoleId,
  } from "../../settings/roles";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { costMark, type CostMark } from "../../usage/costMark";
  import Icon from "../primitives/Icon.svelte";

  let view = $state<RolesView | null>(null);
  let choices = $state<ModelChoice[]>([]);
  let draft = $state<Partial<Record<RoleId, SettingsEntry[]>>>({});
  let rulesDraft = $state<Partial<Record<RoleId, RoleRules>>>({});
  let editingRules = $state<RoleId | null>(null);
  let loading = $state(true);
  let loadError = $state<string | null>(null);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let status = $state<string | null>(null);
  let announcement = $state("");
  let dragging = $state<{ role: RoleId; index: number } | null>(null);
  /** The role whose "Add" is open, and the account picked so far. */
  let adding = $state<{ role: RoleId; account: string | null } | null>(null);
  let list: HTMLElement | undefined = $state();

  const defaultModel = $derived(i18n.t("roles.defaultModel"));
  const changes = $derived(view ? changedRoles(view, draft, rulesDraft) : []);
  /** What a rule can name: a provider (all its models), or one of its models. */
  const ruleOptions = $derived.by(() => {
    const out = new Map<string, string>();
    for (const c of choices) {
      const provider = c.provider ?? c.vendor;
      if (!provider) continue;
      out.set(provider, i18n.t("roles.anyModel", { name: provider }));
      if (c.model) out.set(`${provider}/${c.model}`, `${provider} · ${c.model}`);
    }
    return [...out].map(([value, text]) => ({ value, text }));
  });
  const roleName = (id: RoleId) => i18n.t(roleNameKey(id));
  const label = (e: SettingsEntry) => entryLabel(e, choices, defaultModel);
  const account = (e: Pick<SettingsEntry, "instance_id">) => accountName(e, choices);
  /** The models picker values: `m:` + the model, `m:` alone for the account's default model. */
  const MODEL = "m:";
  /** Accounts that still have a model this list does not hold. */
  const addable = (entries: readonly SettingsEntry[]) =>
    accountChoices(choices).filter((a) => defaultModelOffered(a.instance_id, choices, entries) || modelOptions(a.instance_id, choices, entries).length > 0);
  const message = (cause: unknown) => (cause instanceof Error ? cause.message : String(cause));
  /** The cost mark of `model` on an account (`""`: its default model). */
  function cost(instanceId: string, model: string): CostMark {
    const exact = choices.find((c) => c.instance_id === instanceId && c.model === model);
    const billing = (exact ?? choices.find((c) => c.instance_id === instanceId))?.billing;
    return costMark(exact?.price, { subscription: billing === "subscription" }, (key, params) => i18n.t(key, params));
  }
  /** "opus $$"; a model without a known price keeps its bare name. */
  const marked = (name: string, mark: CostMark) => (mark.mark ? `${name} ${mark.mark}` : name);
  const sameList = (a: readonly SettingsEntry[], b: readonly SettingsEntry[]) =>
    a.length === b.length && a.every((e, i) => entryKey(e) === entryKey(b[i]!));

  function reset(next: RolesView): void {
    view = next;
    draft = Object.fromEntries(next.roles.map((r) => [r.id, effectiveEntries(r, suggestionFor(next, r.id).entries)]));
    rulesDraft = Object.fromEntries(next.roles.map((r) => [r.id, { allow: [...(r.rules?.allow ?? [])], deny: [...(r.rules?.deny ?? [])] }]));
  }

  async function load(): Promise<void> {
    loading = true;
    loadError = null;
    try {
      const [roles, accounts] = await Promise.all([daemon.call({ op: "roles_get" }), daemon.call({ op: "provider_account_list" })]);
      choices = modelChoices(accounts);
      reset(parseRolesView(roles));
    } catch (cause) {
      loadError = i18n.t("roles.loadFailed", { reason: message(cause) });
    } finally {
      loading = false;
    }
  }

  onMount(() => {
    void load();
  });

  // Rankings changed elsewhere (an account was appended as a last fallback): show them,
  // unless the person has unsaved edits here (their save then reports the conflict and reloads).
  let seenRevision = ui.rolesRevision;
  $effect(() => {
    const revision = ui.rolesRevision;
    if (revision === seenRevision) return;
    seenRevision = revision;
    untrack(() => {
      if (!saving && changes.length === 0) void load();
    });
  });

  function setRole(role: RoleId, entries: SettingsEntry[]): void {
    draft = { ...draft, [role]: entries };
    status = null;
  }

  async function focusEntry(role: RoleId, index: number): Promise<void> {
    await tick();
    const entries = list?.querySelectorAll<HTMLElement>(`[data-role="${role}"][data-index]`);
    if (entries && entries.length) entries[Math.max(0, Math.min(entries.length - 1, index))]?.focus();
    else list?.querySelector<HTMLElement>(`[data-testid="role-${role}-add"]`)?.focus();
  }

  async function move(role: RoleId, from: number, to: number, refocus = true): Promise<void> {
    const entries = draft[role] ?? [];
    if (to < 0 || to >= entries.length || to === from) return;
    const next = moveEntry(entries, from, to);
    setRole(role, next);
    announcement = i18n.t("roles.moved", { name: label(next[to]!), position: to + 1, count: next.length });
    // Keep focus on the entry that moved (the arrow button it used may now be disabled).
    if (refocus) await focusEntry(role, to);
  }

  function onKey(role: RoleId, index: number, event: KeyboardEvent): void {
    // Keys pressed on the buttons inside an entry are theirs, not a reorder.
    if (event.target !== event.currentTarget) return;
    const moved = reorderByKey(draft[role] ?? [], index, event.key);
    if (!moved) return;
    event.preventDefault();
    void move(role, index, moved.index);
  }

  function remove(role: RoleId, index: number): void {
    const entries = draft[role] ?? [];
    const gone = entries[index];
    setRole(role, entries.filter((_, i) => i !== index));
    if (gone) announcement = i18n.t("roles.removed", { name: label(gone) });
    void focusEntry(role, index);
  }

  async function focusIn(selector: string): Promise<void> {
    await tick();
    list?.querySelector<HTMLElement>(selector)?.focus();
  }

  function startAdd(role: RoleId): void {
    adding = { role, account: null };
    void focusIn(`[data-testid="role-${role}-add-account"]`);
  }

  function cancelAdd(role: RoleId): void {
    adding = null;
    void focusIn(`[data-testid="role-${role}-add"]`);
  }

  function escapeAdd(role: RoleId, event: KeyboardEvent): void {
    if (event.key !== "Escape") return;
    event.preventDefault();
    cancelAdd(role);
  }

  function pickAccount(role: RoleId, instanceId: string): void {
    adding = { role, account: instanceId || null };
    if (instanceId) void focusIn(`[data-testid="role-${role}-add-model"]`);
  }

  function add(role: RoleId, instanceId: string, model: string): void {
    const entry = { instance_id: instanceId, model };
    if ((draft[role] ?? []).some((e) => entryKey(e) === entryKey(entry))) return;
    const next = [...(draft[role] ?? []), entry];
    setRole(role, next);
    announcement = i18n.t("roles.added", { name: label(entry), position: next.length });
    adding = null;
    void focusIn(`[data-testid="role-${role}-add"]`);
  }

  /** Puts a role's suggestion in its list; saving keeps it, like any other change. */
  function useSuggestion(role: RoleId, entries: readonly SettingsEntry[]): void {
    setRole(role, entries.map((e) => ({ instance_id: e.instance_id, model: e.model })));
    announcement = i18n.t("roles.suggestedUsed", { role: roleName(role) });
  }

  /** Changes one entry's model where it stands: same position, same account. */
  function changeModel(role: RoleId, index: number, model: string): void {
    const entries = draft[role] ?? [];
    const before = entries[index];
    if (!before || before.model === model) return;
    setRole(role, setEntryModel(entries, index, model));
    announcement = i18n.t("roles.modelChanged", { name: account(before), model: model || defaultModel });
    // The entry is drawn again for its new model; keep focus on its picker.
    void focusIn(`[data-role="${role}"][data-index="${index}"] [data-testid="role-entry-model"]`);
  }

  function setRule(role: RoleId, kind: "allow" | "deny", rules: string[]): void {
    // reset() gives every role its rules before the editor that calls this renders.
    const current = rulesDraft[role]!;
    rulesDraft = { ...rulesDraft, [role]: { ...current, [kind]: rules } };
    status = null;
  }

  async function persist(roles: { role: RoleId; entries: SettingsEntry[]; rules?: RoleRules }[]): Promise<void> {
    if (!view || saving || roles.length === 0) return;
    if (roles.some((r) => r.entries.length === 0)) {
      error = i18n.t("roles.empty");
      return;
    }
    saving = true;
    error = null;
    try {
      await daemon.call({ op: "roles_set", roles, expected_revision: view.revision });
      reset(parseRolesView(await daemon.call({ op: "roles_get" })));
      status = i18n.t("roles.saved");
    } catch (cause) {
      const text = message(cause);
      if (/stale|conflict/i.test(text)) {
        await load();
        error = i18n.t("roles.conflict");
      } else error = text;
    } finally {
      saving = false;
    }
  }
</script>

<div class="mx-auto flex max-w-5xl flex-col gap-3 px-6 pb-6" data-testid="settings-roles" bind:this={list}>
  <p class="px-1 text-xs leading-relaxed text-muted">{i18n.t("roles.how")}</p>
  <p class="sr-only" aria-live="polite" data-testid="roles-announcement">{announcement}</p>

  {#if loading && !view}
    <p class="px-1 text-xs text-muted">…</p>
  {:else if loadError}
    <p class="px-1 text-xs text-danger" role="alert">{loadError}</p>
    <button type="button" class="btn btn-sm self-start" onclick={() => void load()} data-testid="roles-retry">{i18n.t("roles.retry")}</button>
  {:else if view}
    {#if choices.length === 0}
      <p class="card p-3 text-xs text-muted" role="status">{i18n.t("roles.noAccounts")}</p>
    {/if}
    {#if view.setupNotice.length}
      <p class="card p-3 text-xs text-muted" data-testid="roles-setup-notice" role="status">
        {i18n.t("roles.setupBanner", { roles: view.setupNotice.map((id) => i18n.t(roleNameKey(id))).join(" · ") })}
      </p>
    {/if}
    {#each view.merged as merged (`${merged.role}@${merged.project ?? ""}`)}
      <div class="card p-3 text-xs text-muted" data-testid="roles-merged-notice" role="status">
        <p>{i18n.t(merged.project ? "roles.mergedBannerProject" : "roles.mergedBanner", { count: merged.orders.length, role: roleName(merged.role), project: merged.project ?? "" })}</p>
        <ul class="mt-1 list-inside list-disc">
          {#each merged.orders as order, i (i)}
            <li>{i18n.t("roles.mergedOrder", { step: order.from, order: order.entries.map((e) => account(e)).join(" → ") })}</li>
          {/each}
        </ul>
      </div>
    {/each}
    {#if view.unusedProjectOrders.length}
      <p class="card p-3 text-xs text-muted" data-testid="roles-unused-project-orders" role="status">
        {i18n.t("roles.unusedProjectsBanner", { projects: view.unusedProjectOrders.join(" · ") })}
      </p>
    {/if}
    {#if view.needsRanking}
      <section class="card flex flex-wrap items-center justify-between gap-3 border-warn/40 bg-warn/10 p-3" data-testid="roles-needs-ranking" role="status">
        <p class="text-xs text-warn">{i18n.t("roles.prompt.banner")}</p>
        {#if hasSuggestions(view)}
          <!-- Saves the suggestions of the roles with no ranking only. -->
          <button type="button" class="btn btn-sm btn-primary" disabled={saving} data-testid="roles-use-all" onclick={() => view && void persist(suggestedRankings(view))}>{i18n.t("roles.useAllSuggestions")}</button>
        {/if}
      </section>
    {/if}

    {#each view.roles as row (row.id)}
      {@const entries = draft[row.id] ?? []}
      {@const listId = `roles-${row.id}-list`}
      {@const accounts = addable(entries)}
      {@const suggestion = suggestionFor(view, row.id)}
      <section class="card flex flex-col gap-2 p-4" data-testid="role-{row.id}">
        <header class="flex flex-wrap items-baseline justify-between gap-2">
          <div class="min-w-0">
            <h3 class="text-[13px] font-medium" data-testid="role-{row.id}-name">{roleName(row.id)}</h3>
            <p class="mt-0.5 text-xs text-muted" data-testid="role-{row.id}-description">{i18n.t(roleHelpKey(row.id))}</p>
          </div>
          <div class="flex flex-wrap items-center gap-1 text-2xs" aria-label={i18n.t("roles.rules")} data-testid="role-{row.id}-rules">
            {#each rulesDraft[row.id]?.allow ?? [] as rule (rule)}
              <span class="chip !h-5">{i18n.t("roles.allow")}: {rule}</span>
            {/each}
            {#each rulesDraft[row.id]?.deny ?? [] as rule (rule)}
              <span class="chip !h-5 text-warn">{i18n.t("roles.deny")}: {rule}</span>
            {/each}
            <button
              type="button"
              class="btn-ghost h-6 px-2 text-2xs"
              aria-label={i18n.t("roles.editRulesFor", { role: roleName(row.id) })}
              aria-expanded={editingRules === row.id}
              aria-controls="roles-{row.id}-rules-editor"
              data-testid="role-{row.id}-edit-rules"
              onclick={() => (editingRules = editingRules === row.id ? null : row.id)}
            >{editingRules === row.id ? i18n.t("roles.rulesDone") : i18n.t("roles.editRules")}</button>
          </div>
        </header>
        {#if editingRules === row.id}
          {@const rules = rulesDraft[row.id] ?? { allow: [], deny: [] }}
          <div id="roles-{row.id}-rules-editor" class="flex flex-col gap-2 rounded-md border border-line p-2" data-testid="role-{row.id}-rules-editor">
            <p class="text-xs text-muted">{i18n.t("roles.rulesHint")}</p>
            {#if !rules.allow.length && !rules.deny.length}<p class="text-xs text-muted">{i18n.t("roles.noRules")}</p>{/if}
            {#each ["allow", "deny"] as const as kind (kind)}
              {@const listName = i18n.t(kind === "allow" ? "roles.allow" : "roles.deny")}
              <div class="flex flex-wrap items-center gap-1.5">
                <span class="w-12 text-2xs {kind === 'allow' ? 'text-ok' : 'text-warn'}">{listName}</span>
                {#each rules[kind] as rule (rule)}
                  <button type="button" class="chip !h-6 hover:line-through" aria-label={i18n.t("roles.removeRule", { rule })} data-testid="role-{row.id}-{kind}-remove-{rule}" onclick={() => setRule(row.id, kind, rules[kind].filter((r) => r !== rule))}>{rule} ×</button>
                {/each}
                <select
                  class="field !h-6 !w-auto !px-1.5 text-xs"
                  aria-label={i18n.t("roles.addRule", { list: listName, role: roleName(row.id) })}
                  data-testid="role-{row.id}-{kind}-add"
                  value=""
                  onchange={(e) => { const v = e.currentTarget.value; if (v && !rules[kind].includes(v)) setRule(row.id, kind, [...rules[kind], v]); e.currentTarget.value = ""; }}
                >
                  <option value="">＋</option>
                  {#each ruleOptions.filter((o) => !rules[kind].includes(o.value)) as o (o.value)}
                    <option value={o.value}>{o.text}</option>
                  {/each}
                </select>
              </div>
            {/each}
          </div>
        {/if}
        {#if suggestion.entries.length}
          {@const top = suggestion.entries[0]!}
          {@const mark = cost(top.instance_id, top.model)}
          <div class="flex flex-wrap items-center gap-x-2 gap-y-1 rounded-md bg-surface-2 px-2 py-1.5 text-xs" data-testid="role-{row.id}-suggested">
            <span class="font-medium text-muted">{i18n.t("roles.suggested")}</span>
            <span class="min-w-0 flex-1" data-testid="role-{row.id}-suggestion">
              {#if suggestion.specific}
                <span class="font-medium" title={mark.tooltip}>{suggestion.label ?? (top.model || defaultModel)}</span>
                · {account(top)}
                {#if mark.mark}· <span title={mark.tooltip} data-testid="cost-mark">{mark.mark}</span>{/if}
                {#if suggestion.reason}<span class="text-muted"> — {suggestion.reason}</span>{/if}
              {:else}
                <span class="text-muted">{i18n.t("roles.noSpecificSuggestion")}</span> · <span title={mark.tooltip}>{marked(label(top), mark)}</span>
              {/if}
            </span>
            <button
              type="button"
              class="btn btn-sm"
              aria-label={i18n.t("roles.suggestedUseFor", { role: roleName(row.id) })}
              data-testid="role-{row.id}-use-suggestion"
              disabled={sameList(entries, suggestion.entries)}
              onclick={() => useSuggestion(row.id, suggestion.entries)}
            >{i18n.t("roles.suggestedUse")}</button>
          </div>
        {/if}
        {#if row.id === "reviewer"}<p class="text-xs text-muted">{i18n.t("roles.reviewer.rule")}</p>{/if}
        {#if !row.saved}<p class="text-xs text-warn" data-testid="role-{row.id}-unset">{i18n.t("roles.notSet")}</p>{/if}

        <p id="{listId}-hint" class="sr-only">{i18n.t("roles.reorderHint")}</p>
        <ol class="flex flex-col gap-1" aria-label={roleName(row.id)} aria-describedby="{listId}-hint">
          {#each entries as entry, index (`${entry.instance_id}/${entry.model}/${index}`)}
            {@const anyOfAccount = choices.find((c) => c.instance_id === entry.instance_id)}
            {@const choice = choiceFor(entry, choices) ?? (anyOfAccount ? { ...anyOfAccount, model: entry.model } : undefined)}
            {@const models = modelOptions(entry.instance_id, choices, entries, entry.model)}
            {@const ruled = choice ? deniedByRules(rulesDraft[row.id] ?? row.rules, choice) : false}
            <!-- A focusable list item is the reorder handle: arrow keys move it, and the buttons inside do the same for pointer users. -->
            <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
            <li
              class="flex items-center gap-2 rounded-md border border-line bg-surface-2 px-2 py-1 text-xs focus-visible:outline focus-visible:outline-2 focus-visible:outline-accent {dragging?.role === row.id && dragging.index === index ? 'opacity-50' : ''}"
              tabindex="0"
              draggable="true"
              data-role={row.id}
              data-index={index}
              data-testid="role-entry"
              aria-label="{index + 1}. {label(entry)}"
              aria-describedby="{listId}-hint"
              onkeydown={(e) => onKey(row.id, index, e)}
              ondragstart={(e) => { dragging = { role: row.id, index }; e.dataTransfer?.setData("text/plain", String(index)); }}
              ondragover={(e) => { if (dragging?.role === row.id) e.preventDefault(); }}
              ondrop={(e) => { e.preventDefault(); if (dragging?.role === row.id) void move(row.id, dragging.index, index, false); dragging = null; }}
              ondragend={() => (dragging = null)}
            >
              <span class="w-4 text-end text-faint" aria-hidden="true">{index + 1}</span>
              <span class="min-w-0 flex-1 truncate">{account(entry)}</span>
              <select
                class="field !h-6 !w-auto max-w-[14rem] !px-1.5 text-xs"
                aria-label={i18n.t("roles.modelOf", { name: account(entry) })}
                title={cost(entry.instance_id, entry.model).tooltip}
                data-testid="role-entry-model"
                value={MODEL + entry.model}
                onchange={(e) => changeModel(row.id, index, e.currentTarget.value.slice(MODEL.length))}
              >
                {#if defaultModelOffered(entry.instance_id, choices, entries, entry.model)}
                  {@const mark = cost(entry.instance_id, "")}
                  <option value={MODEL} title={mark.tooltip}>{marked(i18n.t("roles.defaultModelOption"), mark)}</option>
                {/if}
                {#each models as m (m)}
                  {@const mark = cost(entry.instance_id, m)}
                  <option value={MODEL + m} title={mark.tooltip}>{marked(m, mark)}</option>
                {/each}
              </select>
              {#if ruled}<span class="chip !h-5 text-2xs text-warn">{i18n.t("roles.ruled")}</span>{/if}
              <button type="button" class="btn-ghost h-6 px-1.5" aria-label={i18n.t("roles.moveUp", { name: label(entry) })} data-testid="role-{row.id}-up-{index}" disabled={index === 0} onclick={() => void move(row.id, index, index - 1)}>↑</button>
              <button type="button" class="btn-ghost h-6 px-1.5" aria-label={i18n.t("roles.moveDown", { name: label(entry) })} data-testid="role-{row.id}-down-{index}" disabled={index === entries.length - 1} onclick={() => void move(row.id, index, index + 1)}>↓</button>
              <button type="button" class="btn-ghost h-6 px-1.5" aria-label={i18n.t("roles.remove", { name: label(entry) })} data-testid="role-{row.id}-remove-{index}" onclick={() => remove(row.id, index)}>×</button>
            </li>
          {/each}
        </ol>
        {#if entries.length === 0}<p class="text-xs text-warn">{i18n.t("roles.empty")}</p>{/if}
        {#if adding?.role === row.id}
          {@const picked = adding.account}
          <div class="flex flex-wrap items-center gap-1.5" role="group" aria-label={i18n.t("roles.addTo", { role: roleName(row.id) })} data-testid="role-{row.id}-adder">
            <select
              class="field !h-7 !w-auto text-xs"
              aria-label={i18n.t("roles.pickAccountFor", { role: roleName(row.id) })}
              data-testid="role-{row.id}-add-account"
              onkeydown={(e) => escapeAdd(row.id, e)}
              value={picked ?? ""}
              onchange={(e) => pickAccount(row.id, e.currentTarget.value)}
            >
              <option value="" disabled>{i18n.t("roles.pickAccount")}</option>
              {#each accounts as a (a.instance_id)}
                <option value={a.instance_id}>{a.label}</option>
              {/each}
            </select>
            {#if picked}
              <select
                class="field !h-7 !w-auto text-xs"
                aria-label={i18n.t("roles.pickModelFor", { account: account({ instance_id: picked }), role: roleName(row.id) })}
                data-testid="role-{row.id}-add-model"
                onkeydown={(e) => escapeAdd(row.id, e)}
                value=""
                onchange={(e) => { const v = e.currentTarget.value; if (v.startsWith(MODEL)) add(row.id, picked, v.slice(MODEL.length)); }}
              >
                <option value="" disabled>{i18n.t("roles.pickModel")}</option>
                {#if defaultModelOffered(picked, choices, entries)}
                  {@const mark = cost(picked, "")}
                  <option value={MODEL} title={mark.tooltip}>{marked(i18n.t("roles.defaultModelOption"), mark)}</option>
                {/if}
                {#each modelOptions(picked, choices, entries) as m (m)}
                  {@const mark = cost(picked, m)}
                  <option value={MODEL + m} title={mark.tooltip}>{marked(m, mark)}</option>
                {/each}
              </select>
            {/if}
            <button type="button" class="btn-ghost h-7 px-2 text-xs" onclick={() => cancelAdd(row.id)} data-testid="role-{row.id}-add-cancel">{i18n.t("roles.cancelAdd")}</button>
          </div>
        {:else if accounts.length}
          <button
            type="button"
            class="btn btn-sm self-start"
            data-testid="role-{row.id}-add"
            aria-label={i18n.t("roles.addTo", { role: roleName(row.id) })}
            onclick={() => startAdd(row.id)}
          ><Icon name="plus" size={13} />{i18n.t("roles.add")}</button>
        {/if}
      </section>
    {/each}

    <div class="sticky bottom-0 flex flex-wrap items-center justify-end gap-2 bg-bg py-2">
      {#if error}<p class="me-auto text-xs text-danger" role="alert">{error}</p>{:else if status}<p class="me-auto text-xs text-ok" role="status">{status}</p>{/if}
      <button type="button" class="btn btn-sm btn-ghost" disabled={saving || changes.length === 0} onclick={() => view && reset(view)} data-testid="roles-discard">{i18n.t("roles.discard")}</button>
      <button type="button" class="btn btn-sm btn-primary" disabled={saving || changes.length === 0} data-testid="roles-save" onclick={() => void persist(changes)}>{i18n.t("roles.save")}</button>
    </div>
  {/if}
</div>
