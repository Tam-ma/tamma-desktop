<!--
  The message box's account + model picker and its options menu (after T3 Code's composer
  picker: apps/web/src/components/chat/ProviderModelPicker.tsx, ModelPickerContent.tsx:1031-1110
  for the search box keys, ModelListRow.tsx:46-104 for one row, TraitsPicker.tsx:425-500 for the
  options menu).

  One compact button names the account and model the next message uses; it opens a searchable
  list grouped by account with "Default for this project" first. Next to it, a menu offers only
  the options the current model supports. The choice is kept per conversation (lib/stores/ui)
  and travels with the next message through `daemon.sendOrc`.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { DropdownMenu, Popover } from "bits-ui";
  import { tick } from "svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import { findModel, groupedRows, pickerRows, searchRows, type ModelOption, type PickerRow } from "../../chat/model-picker";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { usage } from "../../stores/usage.svelte";
  import { formatResetTime, onlyTryAgain, workResumesAt } from "../../usage/limits";
  import {
    CLAUDE_USAGE_SETTINGS_URL,
    isClaudeProvider,
    selectedClaudeExhausted,
    selectedClaudeWeeklyLimit,
  } from "../../usage/claude-limits";
  import Icon from "../primitives/Icon.svelte";
  import LimitBar from "../usage/LimitBar.svelte";
  import TryAgainButton from "../usage/TryAgainButton.svelte";

  let {
    projectId,
    fallbackLabel,
    disabled = false,
  }: { projectId: string | null; fallbackLabel: string; disabled?: boolean } = $props();

  let open = $state(false);
  let query = $state("");
  let highlighted = $state(0);
  let search = $state<HTMLInputElement | null>(null);
  /** The rendered option rows, by key, so the highlighted one can be scrolled into view. */
  let optionEls = $state<Record<string, HTMLElement>>({});
  const listId = `model-list-${Math.random().toString(36).slice(2, 8)}`;

  const catalog = $derived(daemon.modelCatalog);
  // A pick whose account or model has gone (signed out, removed) follows the default again.
  const pick = $derived.by(() => {
    const saved = ui.chatPickFor(projectId);
    return saved && findModel(catalog, saved.instance_id, saved.model) ? saved : null;
  });
  // The project default is what the routing order resolves to; the fallback label stands in only
  // until that is known, and the trigger and the options menu always agree on it.
  const defaultSelection = $derived.by(() => {
    const resolved = daemon.chatModel;
    return resolved ? findModel(catalog, resolved.instance_id, resolved.model) : null;
  });
  const rows = $derived(pickerRows(catalog));
  /** Each account's limits, by account id (shown under the account's name). */
  const limitOf = (id: string) => usage.accounts.find((a) => a.id === id)?.limit ?? null;
  /** Every account is out: when work resumes (null = not known yet). */
  const resumes = $derived(workResumesAt(usage.accounts));
  /** Out accounts only Try again can check (no quiet read, no reset time). */
  const tryOnly = $derived(resumes === null ? onlyTryAgain(usage.accounts) : []);
  const shown = $derived(searchRows(rows, query));
  const groups = $derived(groupedRows(shown));
  const defaultLabel = $derived(
    defaultSelection
      ? `${defaultSelection.account.label} · ${defaultSelection.model.label || i18n.t("chat.model.accountDefault")}`
      : fallbackLabel,
  );
  const current = $derived(pick ? findModel(catalog, pick.instance_id, pick.model) : defaultSelection);
  const selectedAccount = $derived(
    current ? usage.accounts.find((a) => a.id === current.account.instance_id) : undefined,
  );
  const selectedClaudeWeekly = $derived(
    selectedClaudeWeeklyLimit(selectedAccount, current?.model.id),
  );
  const selectedClaudeOut = $derived(
    selectedClaudeExhausted(selectedAccount, current?.model.id, selectedClaudeWeekly),
  );
  // Show Claude account limits in the picker ONLY for the currently selected Claude account
  // (nothing about Claude while another provider or another Claude account is selected).
  const showGroupLimit = (account: { instance_id: string; provider: string }): boolean => {
    if (isClaudeProvider(account.provider)) {
      return current?.account.instance_id === account.instance_id;
    }
    return true;
  };
  const options = $derived<ModelOption[]>(current?.model.options ?? []);
  const currentLabel = $derived(current?.model.label || i18n.t("chat.model.accountDefault"));
  const triggerLabel = $derived(pick && current ? `${current.account.label} · ${currentLabel}` : defaultLabel);
  const effortValue = $derived(pick?.options?.reasoning_effort ?? "");
  const fastValue = $derived(pick?.options?.fast_mode === true ? "on" : pick?.options?.fast_mode === false ? "off" : "");
  const summary = $derived.by(() => {
    const parts: string[] = [];
    const effort = options.find((o) => o.id === "reasoning_effort");
    if (effort && effort.type === "select") {
      const chosen = effort.choices.find((c) => c.id === effortValue);
      if (chosen) parts.push(chosen.label);
    }
    if (fastValue === "on") parts.push(i18n.t("chat.model.fast_mode"));
    return parts.join(" · ");
  });

  // Search text and highlight start fresh every time the list opens; focus lands in the search.
  $effect(() => {
    if (!open) return;
    query = "";
    highlighted = 0;
    void tick().then(() => search?.focus());
    // Refresh the discovered accounts behind the list (a sign-in or a refresh may have changed them).
    void daemon.loadChatProvider().catch(() => {});
  });

  // The keyboard moves the highlight, not the focus: keep the highlighted row in the viewport.
  $effect(() => {
    const row = shown[highlighted];
    if (row) optionEls[row.key]?.scrollIntoView({ block: "nearest" });
  });

  function choose(row: PickerRow | undefined): void {
    if (!row || row.disabled || !projectId) return;
    ui.setChatPick(projectId, row.account && row.model ? { instance_id: row.account.instance_id, model: row.model.id } : null);
    open = false;
  }

  function onSearchKey(e: KeyboardEvent): void {
    if (e.key === "Escape") {
      e.preventDefault();
      open = false;
      return;
    }
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      const dir = e.key === "ArrowDown" ? 1 : -1;
      highlighted = shown.length ? (highlighted + dir + shown.length) % shown.length : 0;
      return;
    }
    if (e.key === "Home" || e.key === "End") {
      e.preventDefault();
      highlighted = e.key === "Home" ? 0 : Math.max(0, shown.length - 1);
      return;
    }
    if (e.key === "Enter") {
      e.preventDefault();
      choose(shown[highlighted]);
    }
  }

  /** `undefined` leaves the option to the tool's own default; Off is an explicit `false`. */
  function setOption(id: ModelOption["id"], value: string | boolean | undefined): void {
    // An option chosen while the project default is shown applies to that model for this conversation.
    const base = pick ?? (current ? { instance_id: current.account.instance_id, model: current.model.id } : null);
    if (!projectId || !base) return;
    const next = { ...(pick?.options ?? {}) };
    if (id === "reasoning_effort") {
      if (value === undefined || value === "") delete next.reasoning_effort;
      else next.reasoning_effort = String(value);
    } else if (value === undefined || value === "") delete next.fast_mode;
    else next.fast_mode = value === true || value === "on";
    ui.setChatPick(projectId, { instance_id: base.instance_id, model: base.model, ...(Object.keys(next).length ? { options: next } : {}) });
  }
</script>

<Popover.Root bind:open>
  <Popover.Trigger
    type="button"
    class="flex h-7 max-w-64 min-w-0 items-center gap-1.5 rounded-full px-2.5 text-xs text-muted transition-colors hover:bg-hover hover:text-fg disabled:cursor-not-allowed disabled:opacity-60"
    aria-label="{i18n.t('chat.model.pick')}: {triggerLabel}"
    title={i18n.t("chat.model.pick")}
    data-testid="composer-provider"
    disabled={disabled}
  >
    <Icon name="cpu" size={13} class="shrink-0" /><span class="truncate">{triggerLabel}</span><Icon name="chevronDown" size={12} class="shrink-0 text-faint" />
  </Popover.Trigger>
  <Popover.Portal>
    <Popover.Content side="top" align="start" sideOffset={8} class="z-50 w-80 pop-surface p-1 text-xs" data-testid="model-picker">
      <input {...plainText} data-testid="model-picker-search"
        bind:this={search}
        type="text"
        role="combobox"
        aria-expanded="true"
        aria-controls={listId}
        aria-autocomplete="list"
        aria-activedescendant={shown[highlighted] ? `${listId}-${highlighted}` : undefined}
        aria-label={i18n.t("chat.model.search")}
        placeholder={i18n.t("chat.model.search")}
        class="mb-1 h-8 w-full rounded-control border border-border bg-surface px-2.5 text-xs placeholder:text-faint focus:border-accent focus:outline-none"
        value={query}
        oninput={(e) => {
          query = e.currentTarget.value;
          highlighted = 0;
        }}
        onkeydown={onSearchKey}
      />
      {#if shown.length <= 1 && query.trim()}
        <p class="px-2.5 py-3 text-muted" data-testid="model-picker-empty">{i18n.t("chat.model.noMatch")}</p>
      {/if}
      {#if selectedClaudeOut.exhausted}
        <p class="mb-1 rounded-control bg-danger/10 px-2.5 py-1.5 text-2xs text-danger" role="status" data-testid="model-picker-claude-out">
          {selectedClaudeOut.resetsAt !== null
            ? i18n.t("limits.outUntil", { time: formatResetTime(selectedClaudeOut.resetsAt) })
            : i18n.t("limits.outUnknown")}
          · <a href={CLAUDE_USAGE_SETTINGS_URL} target="_blank" rel="noopener noreferrer" class="underline hover:text-fg" data-testid="model-picker-claude-usage-link">{i18n.t("limits.claudeUsageLink")}</a>
        </p>
      {/if}
      {#if resumes !== undefined}
        <p class="mb-1 rounded-control bg-danger/10 px-2.5 py-1.5 text-2xs text-danger" role="status" data-testid="work-resumes">
          {resumes !== null
            ? i18n.t("limits.workResumes", { time: formatResetTime(resumes) })
            : tryOnly.length
              ? i18n.t("limits.cantTellNamed", { account: tryOnly.map((a) => a.label).join(", ") })
              : i18n.t("limits.workResumesUnknown")}
          {#each tryOnly as a (a.id)}
            <span class="ms-1"><TryAgainButton id={a.id} label={a.label} /></span>
          {/each}
        </p>
      {/if}
      <div role="listbox" id={listId} aria-label={i18n.t("chat.model.groups")} class="max-h-72 overflow-y-auto">
        {#each groups as group (group.key)}
          {#if group.account === null}
            {@const row = group.rows[0]}
            {@const i = group.offset}
            <button
              type="button"
              id="{listId}-{i}"
              role="option"
              aria-selected={!pick}
              tabindex="-1"
              bind:this={optionEls[row.key]}
              class="flex w-full items-center gap-2 rounded-control px-2.5 py-1.5 text-start {i === highlighted ? 'bg-active' : 'hover:bg-hover'}"
              data-testid="model-picker-default"
              onclick={() => choose(row)}
            >
              <Icon name="route" size={13} class="shrink-0 text-faint" />
              <span class="flex min-w-0 flex-1 flex-col">
                <span class="truncate">{i18n.t("chat.model.default")}</span>
                <span class="truncate text-2xs text-faint" data-testid="model-picker-default-detail">{defaultSelection ? defaultLabel : i18n.t("chat.model.followsSettings")}</span>
              </span>
              {#if !pick}<Icon name="check" size={12} class="shrink-0" />{/if}
            </button>
          {:else}
            <div role="group" aria-label={group.account.label} data-testid="model-picker-group">
              <div class="px-2.5 pt-1.5 pb-1 text-2xs font-semibold text-faint">{group.account.label}</div>
              {#if showGroupLimit(group.account)}
                <div class="px-2.5 pb-1" data-testid="model-picker-limits"><LimitBar limit={limitOf(group.account.instance_id)} compact /></div>
              {/if}
              {#each group.rows as row, j (row.key)}
                {@const i = group.offset + j}
                {@const selected = pick?.instance_id === group.account?.instance_id && pick.model === row.model?.id}
                <button
                  type="button"
                  id="{listId}-{i}"
                  role="option"
                  aria-selected={selected}
                  aria-disabled={row.disabled}
                  tabindex="-1"
                  bind:this={optionEls[row.key]}
                  class="flex w-full items-center gap-2 rounded-control px-2.5 py-1.5 text-start disabled:cursor-not-allowed {i === highlighted ? 'bg-active' : 'hover:bg-hover'} {row.disabled ? 'text-faint' : ''}"
                  data-testid="model-picker-model"
                  disabled={row.disabled}
                  onclick={() => choose(row)}
                >
                  <span class="flex min-w-0 flex-1 flex-col">
                    <span class="truncate">{row.model?.label || i18n.t("chat.model.accountDefault")}</span>
                    <span class="truncate text-2xs text-faint">{group.account.label}</span>
                    {#if current?.account.instance_id === group.account?.instance_id && current?.model.id === row.model?.id && selectedClaudeWeekly}
                      <span class="truncate text-2xs text-muted" data-testid="model-picker-claude-weekly">
                        {selectedClaudeWeekly.resetsAt !== null
                          ? i18n.t("limits.modelUsedResets", {
                              window: selectedClaudeWeekly.label,
                              percent: Math.round(selectedClaudeWeekly.usedPct),
                              time: formatResetTime(selectedClaudeWeekly.resetsAt),
                            })
                          : i18n.t("limits.modelUsed", {
                              window: selectedClaudeWeekly.label,
                              percent: Math.round(selectedClaudeWeekly.usedPct),
                            })}
                      </span>
                    {/if}
                  </span>
                  {#if row.disabled}<span class="text-2xs text-faint">{i18n.t("chat.model.unavailable")}</span>{/if}
                  {#if selected}<Icon name="check" size={12} class="shrink-0" />{/if}
                </button>
              {/each}
            </div>
          {/if}
        {/each}
      </div>
    </Popover.Content>
  </Popover.Portal>
</Popover.Root>

{#if selectedClaudeOut.exhausted}
  <span class="ms-1 flex min-w-0 items-center gap-1 truncate text-2xs text-danger" role="status" data-testid="claude-selected-out">
    <span class="truncate">
      {selectedClaudeOut.resetsAt !== null
        ? i18n.t("limits.outUntil", { time: formatResetTime(selectedClaudeOut.resetsAt) })
        : i18n.t("limits.outUnknown")}
    </span>
    <a
      href={CLAUDE_USAGE_SETTINGS_URL}
      target="_blank"
      rel="noopener noreferrer"
      class="shrink-0 underline hover:text-fg"
      data-testid="claude-usage-link"
    >{i18n.t("limits.claudeUsageLink")}</a>
  </span>
{:else if selectedClaudeWeekly}
  <span class="ms-1 min-w-0 truncate text-2xs text-faint" data-testid="claude-selected-weekly">
    {selectedClaudeWeekly.resetsAt !== null
      ? i18n.t("limits.modelUsedResets", {
          window: selectedClaudeWeekly.label,
          percent: Math.round(selectedClaudeWeekly.usedPct),
          time: formatResetTime(selectedClaudeWeekly.resetsAt),
        })
      : i18n.t("limits.modelUsed", {
          window: selectedClaudeWeekly.label,
          percent: Math.round(selectedClaudeWeekly.usedPct),
        })}
  </span>
{/if}

{#if options.length}
  <DropdownMenu.Root>
    <DropdownMenu.Trigger
      type="button"
      class="flex h-7 shrink-0 items-center gap-1.5 rounded-full px-2.5 text-xs text-muted transition-colors hover:bg-hover hover:text-fg disabled:cursor-not-allowed disabled:opacity-60"
      aria-label="{i18n.t('chat.model.options')}: {summary || i18n.t('chat.model.defaultChoice')}"
      title={i18n.t("chat.model.optionsFor", { model: currentLabel })}
      data-testid="model-options"
      disabled={disabled}
    >
      <Icon name="gauge" size={13} /><span class="truncate">{summary || i18n.t("chat.model.options")}</span>
    </DropdownMenu.Trigger>
    <DropdownMenu.Portal>
      <DropdownMenu.Content preventScroll={false} class="z-50 min-w-56 pop-surface p-1 text-xs" align="start" side="top" sideOffset={8} data-testid="model-options-menu">
        {#each options as option, index (option.id)}
          {#if index > 0}<DropdownMenu.Separator class="my-1 h-px bg-line" />{/if}
          <DropdownMenu.Group>
            <DropdownMenu.GroupHeading class="px-2 pt-1.5 pb-1 text-2xs font-semibold text-faint">{option.label}</DropdownMenu.GroupHeading>
            {#if option.type === "select"}
              <DropdownMenu.RadioGroup value={effortValue} onValueChange={(v) => setOption(option.id, v || undefined)}>
                <DropdownMenu.RadioItem value="" closeOnSelect={false} class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" data-testid="model-option-{option.id}-default">
                  {#snippet children({ checked })}
                    <span class="flex-1">{i18n.t("chat.model.defaultChoice")}</span>
                    {#if checked}<Icon name="check" size={12} />{/if}
                  {/snippet}
                </DropdownMenu.RadioItem>
                {#each option.choices as choice (choice.id)}
                  <DropdownMenu.RadioItem value={choice.id} closeOnSelect={false} class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" data-testid="model-option-{option.id}-{choice.id}">
                    {#snippet children({ checked })}
                      <span class="flex-1">{choice.label}{#if choice.is_default}<span class="ms-1.5 text-2xs text-faint">{i18n.t("chat.model.defaultChoice")}</span>{/if}</span>
                      {#if checked}<Icon name="check" size={12} />{/if}
                    {/snippet}
                  </DropdownMenu.RadioItem>
                {/each}
              </DropdownMenu.RadioGroup>
            {:else}
              <DropdownMenu.RadioGroup value={fastValue} onValueChange={(v) => setOption(option.id, v === "on" ? true : v === "off" ? false : undefined)}>
                <DropdownMenu.RadioItem value="" closeOnSelect={false} class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" data-testid="model-option-{option.id}-default">
                  {#snippet children({ checked })}
                    <span class="flex-1">{i18n.t("chat.model.defaultChoice")}</span>
                    {#if checked}<Icon name="check" size={12} />{/if}
                  {/snippet}
                </DropdownMenu.RadioItem>
                <DropdownMenu.RadioItem value="on" closeOnSelect={false} class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" data-testid="model-option-{option.id}-on">
                  {#snippet children({ checked })}
                    <span class="flex-1">{i18n.t("chat.model.on")}</span>
                    {#if checked}<Icon name="check" size={12} />{/if}
                  {/snippet}
                </DropdownMenu.RadioItem>
                <DropdownMenu.RadioItem value="off" closeOnSelect={false} class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" data-testid="model-option-{option.id}-off">
                  {#snippet children({ checked })}
                    <span class="flex-1">{i18n.t("chat.model.off")}</span>
                    {#if checked}<Icon name="check" size={12} />{/if}
                  {/snippet}
                </DropdownMenu.RadioItem>
              </DropdownMenu.RadioGroup>
            {/if}
          </DropdownMenu.Group>
        {/each}
      </DropdownMenu.Content>
    </DropdownMenu.Portal>
  </DropdownMenu.Root>
{/if}
