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
  import { DropdownMenu, Popover } from "bits-ui";
  import { tick } from "svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import { findModel, pickerRows, searchRows, type CatalogAccount, type ModelOption, type PickerRow } from "../../chat/model-picker";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";

  let { projectId, defaultLabel, disabled = false }: { projectId: string | null; defaultLabel: string; disabled?: boolean } = $props();

  let open = $state(false);
  let query = $state("");
  let highlighted = $state(0);
  let search = $state<HTMLInputElement | null>(null);
  const listId = `model-list-${Math.random().toString(36).slice(2, 8)}`;

  const catalog = $derived(daemon.modelCatalog);
  // A pick whose account or model has gone (signed out, removed) follows the default again.
  const pick = $derived.by(() => {
    const saved = ui.chatPickFor(projectId);
    return saved && findModel(catalog, saved.instance_id, saved.model) ? saved : null;
  });
  const rows = $derived(pickerRows(catalog));
  const shown = $derived(searchRows(rows, query));
  const current = $derived.by(() => {
    if (pick) return findModel(catalog, pick.instance_id, pick.model);
    const fallback = daemon.chatModel;
    return fallback ? findModel(catalog, fallback.instance_id, fallback.model) : null;
  });
  const options = $derived<ModelOption[]>(current?.model.options ?? []);
  const triggerLabel = $derived(pick ? `${current?.account.label ?? ""} · ${current?.model.label || i18n.t("chat.model.accountDefault")}` : defaultLabel);
  const summary = $derived.by(() => {
    if (!pick?.options) return "";
    const parts: string[] = [];
    const effort = options.find((o) => o.id === "reasoning_effort");
    if (effort && effort.type === "select") {
      const chosen = effort.choices.find((c) => c.id === pick.options?.reasoning_effort);
      if (chosen) parts.push(chosen.label);
    }
    if (pick.options.fast_mode) parts.push(i18n.t("chat.model.fast_mode"));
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

  function setOption(id: ModelOption["id"], value: string | boolean | undefined): void {
    // An option chosen while the project default is shown applies to that model for this conversation.
    const base = pick ?? (current ? { instance_id: current.account.instance_id, model: current.model.id } : null);
    if (!projectId || !base) return;
    const next = { ...(pick?.options ?? {}) };
    if (id === "reasoning_effort") {
      if (value === undefined) delete next.reasoning_effort;
      else next.reasoning_effort = String(value);
    } else if (value === undefined || value === false) delete next.fast_mode;
    else next.fast_mode = true;
    ui.setChatPick(projectId, { instance_id: base.instance_id, model: base.model, ...(Object.keys(next).length ? { options: next } : {}) });
  }
</script>

<Popover.Root bind:open>
  <Popover.Trigger
    type="button"
    class="flex h-7 max-w-56 min-w-0 items-center gap-1.5 rounded-full px-2.5 text-xs text-muted transition-colors hover:bg-hover hover:text-fg disabled:cursor-not-allowed disabled:opacity-60"
    aria-label="{i18n.t('chat.model.pick')}: {triggerLabel}"
    title={i18n.t("chat.model.pick")}
    data-testid="composer-provider"
    disabled={disabled}
  >
    <Icon name="cpu" size={13} class="shrink-0" /><span class="truncate">{triggerLabel}</span><Icon name="chevronDown" size={12} class="shrink-0 text-faint" />
  </Popover.Trigger>
  <Popover.Portal>
    <Popover.Content side="top" align="start" sideOffset={8} class="z-50 w-80 pop-surface p-1 text-xs" data-testid="model-picker">
      <input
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
      <div role="listbox" id={listId} aria-label={i18n.t("chat.model.groups")} class="max-h-72 overflow-y-auto">
        {#each shown as row, i (row.key)}
          {#if row.account === null}
            <button
              type="button"
              id="{listId}-{i}"
              role="option"
              aria-selected={!pick}
              tabindex="-1"
              class="flex w-full items-center gap-2 rounded-control px-2.5 py-1.5 text-start {i === highlighted ? 'bg-active' : 'hover:bg-hover'}"
              data-testid="model-picker-default"
              onclick={() => choose(row)}
            >
              <Icon name="route" size={13} class="shrink-0 text-faint" />
              <span class="flex min-w-0 flex-1 flex-col">
                <span class="truncate">{i18n.t("chat.model.default")}</span>
                <span class="truncate text-2xs text-faint" data-testid="model-picker-default-detail">{daemon.chatProvider || i18n.t("chat.model.followsSettings")}</span>
              </span>
              {#if !pick}<Icon name="check" size={12} class="shrink-0" />{/if}
            </button>
          {:else if row.model}
            <div role="group" aria-label={row.account.label}>
              {#if i === 0 || shown[i - 1]?.account?.instance_id !== row.account.instance_id}
                <div class="px-2.5 pt-1.5 pb-1 text-2xs font-semibold text-faint">{row.account.label}</div>
              {/if}
              <button
                type="button"
                id="{listId}-{i}"
                role="option"
                aria-selected={pick?.instance_id === row.account.instance_id && pick.model === row.model.id}
                aria-disabled={row.disabled}
                tabindex="-1"
                class="flex w-full items-center gap-2 rounded-control px-2.5 py-1.5 text-start disabled:cursor-not-allowed {i === highlighted ? 'bg-active' : 'hover:bg-hover'} {row.disabled ? 'text-faint' : ''}"
                data-testid="model-picker-model"
                disabled={row.disabled}
                onclick={() => choose(row)}
              >
                <span class="flex min-w-0 flex-1 flex-col">
                  <span class="truncate">{row.model.label || i18n.t("chat.model.accountDefault")}</span>
                  <span class="truncate text-2xs text-faint">{row.account.label}</span>
                </span>
                {#if row.disabled}<span class="text-2xs text-faint">{i18n.t("chat.model.unavailable")}</span>{/if}
                {#if pick?.instance_id === row.account.instance_id && pick.model === row.model.id}<Icon name="check" size={12} class="shrink-0" />{/if}
              </button>
            </div>
          {/if}
        {/each}
        {#if !rows.length}
          <p class="px-2.5 py-3 text-muted" data-testid="model-picker-none">{i18n.t("chat.noProvider")}</p>
        {/if}
      </div>
    </Popover.Content>
  </Popover.Portal>
</Popover.Root>

{#if options.length}
  <DropdownMenu.Root>
    <DropdownMenu.Trigger
      type="button"
      class="flex h-7 shrink-0 items-center gap-1.5 rounded-full px-2.5 text-xs text-muted transition-colors hover:bg-hover hover:text-fg disabled:cursor-not-allowed disabled:opacity-60"
      aria-label="{i18n.t('chat.model.options')}: {summary || i18n.t('chat.model.defaultChoice')}"
      title={i18n.t("chat.model.optionsFor", { model: current?.model.label || i18n.t("chat.model.accountDefault") })}
      data-testid="model-options"
      disabled={disabled}
    >
      <Icon name="gauge" size={13} /><span class="truncate">{summary || i18n.t("chat.model.options")}</span>
    </DropdownMenu.Trigger>
    <DropdownMenu.Portal>
      <DropdownMenu.Content class="z-50 min-w-56 pop-surface p-1 text-xs" align="start" side="top" sideOffset={8} data-testid="model-options-menu">
        {#each options as option, index (option.id)}
          {#if index > 0}<DropdownMenu.Separator class="my-1 h-px bg-line" />{/if}
          <div class="px-2 pt-1.5 pb-1 text-2xs font-semibold text-faint">{option.label}</div>
          {#if option.type === "select"}
            <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" onSelect={() => setOption(option.id, undefined)} data-testid="model-option-{option.id}-default">
              <span class="flex-1">{i18n.t("chat.model.defaultChoice")}</span>
              {#if !pick?.options?.reasoning_effort}<Icon name="check" size={12} />{/if}
            </DropdownMenu.Item>
            {#each option.choices as choice (choice.id)}
              <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" onSelect={() => setOption(option.id, choice.id)} data-testid="model-option-{option.id}-{choice.id}">
                <span class="flex-1">{choice.label}{#if choice.is_default}<span class="ms-1.5 text-2xs text-faint">{i18n.t("chat.model.defaultChoice")}</span>{/if}</span>
                {#if pick?.options?.reasoning_effort === choice.id}<Icon name="check" size={12} />{/if}
              </DropdownMenu.Item>
            {/each}
          {:else}
            <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" onSelect={() => setOption(option.id, true)} data-testid="model-option-{option.id}-on">
              <span class="flex-1">{i18n.t("chat.model.on")}</span>
              {#if pick?.options?.fast_mode}<Icon name="check" size={12} />{/if}
            </DropdownMenu.Item>
            <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" onSelect={() => setOption(option.id, false)} data-testid="model-option-{option.id}-off">
              <span class="flex-1">{i18n.t("chat.model.off")}</span>
              {#if !pick?.options?.fast_mode}<Icon name="check" size={12} />{/if}
            </DropdownMenu.Item>
          {/if}
        {/each}
      </DropdownMenu.Content>
    </DropdownMenu.Portal>
  </DropdownMenu.Root>
{/if}
