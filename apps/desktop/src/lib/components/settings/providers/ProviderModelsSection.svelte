<!--
  Per-provider models section modeled on T3 Code's ProviderModelsSection:
  discovered + custom models, Refresh models, filter (>8), Favorites / All / Hidden
  groups, favorite star, move up/down, hide/show toggle, bulk Enable/Disable all,
  and Add/Remove custom model.
-->
<script lang="ts">
  import { i18n } from "../../../i18n/i18n.svelte";
  import Icon from "../../primitives/Icon.svelte";
  import { getDriverMeta } from "./providerDriverMeta";
  import {
    deriveModelsForDisplay,
    groupModelsForDisplay,
    MODEL_FILTER_THRESHOLD,
    modelGroupOf,
    moveModelInGroup,
    nextHiddenModelsForBulkToggle,
    validateCustomModelSlug,
    type ProviderModelItem,
  } from "./ProvidersSettingsPanel.logic";

  let {
    instanceId,
    driver,
    discoveredModels,
    customModels,
    hiddenModels,
    favoriteModels,
    modelOrder,
    refreshing = false,
    canRefresh = true,
    onRefreshModels,
    onCustomModelsChange,
    onHiddenModelsChange,
    onToggleFavorite,
    onModelOrderChange,
  }: {
    instanceId: string;
    driver: string;
    discoveredModels: readonly string[];
    customModels: readonly string[];
    hiddenModels: readonly string[];
    favoriteModels: readonly string[];
    modelOrder: readonly string[];
    refreshing?: boolean;
    canRefresh?: boolean;
    onRefreshModels: () => Promise<void>;
    onCustomModelsChange: (next: string[]) => void;
    onHiddenModelsChange: (next: string[]) => void;
    onToggleFavorite: (slug: string) => void;
    onModelOrderChange: (next: string[]) => void;
  } = $props();

  let filter = $state("");
  let isAdding = $state(false);
  let draftSlug = $state("");
  let error = $state<string | null>(null);

  const meta = $derived(getDriverMeta(driver));
  const models = $derived(deriveModelsForDisplay(discoveredModels, customModels));
  const hiddenSet = $derived(new Set(hiddenModels));
  const favoriteSet = $derived(new Set(favoriteModels));
  const displayModels = $derived(
    groupModelsForDisplay(models, {
      favoriteModels: favoriteSet,
      hiddenModels: hiddenSet,
      modelOrder,
    }),
  );

  const showFilter = $derived(models.length > MODEL_FILTER_THRESHOLD);
  const normalizedFilter = $derived(filter.trim().toLowerCase());
  const isFiltering = $derived(showFilter && normalizedFilter.length > 0);
  const visibleModels = $derived(
    isFiltering
      ? displayModels.filter(
          (m) => m.name.toLowerCase().includes(normalizedFilter) || m.slug.toLowerCase().includes(normalizedFilter),
        )
      : displayModels,
  );

  const builtInModels = $derived(models.filter((m) => !m.isCustom));
  const allBuiltInHidden = $derived(
    builtInModels.length > 0 && builtInModels.every((m) => hiddenSet.has(m.slug)),
  );
  const favoriteCount = $derived(displayModels.filter((m) => favoriteSet.has(m.slug)).length);
  const hiddenCount = $derived(displayModels.filter((m) => !m.isCustom && hiddenSet.has(m.slug)).length);

  function handleAdd(): void {
    const res = validateCustomModelSlug(
      draftSlug,
      builtInModels.map((m) => m.slug),
      customModels,
    );
    if (!res.ok) {
      error = res.error;
      return;
    }
    onCustomModelsChange([...customModels, res.slug]);
    draftSlug = "";
    error = null;
    isAdding = false;
  }

  function handleRemove(slug: string): void {
    onCustomModelsChange(customModels.filter((s) => s !== slug));
    onModelOrderChange(modelOrder.filter((s) => s !== slug));
    if (favoriteSet.has(slug)) onToggleFavorite(slug);
  }

  function handleSetHidden(slug: string, hidden: boolean): void {
    if (hidden === hiddenSet.has(slug)) return;
    onHiddenModelsChange(hidden ? [...hiddenModels, slug] : hiddenModels.filter((s) => s !== slug));
  }

  function handleMove(slug: string, dir: -1 | 1): void {
    const next = moveModelInGroup(displayModels, slug, dir, favoriteSet, hiddenSet);
    if (next) onModelOrderChange(next);
  }

  function startsGroup(index: number, item: ProviderModelItem): boolean {
    if (index === 0) return true;
    const prev = visibleModels[index - 1];
    return !prev || modelGroupOf(prev, favoriteSet, hiddenSet) !== modelGroupOf(item, favoriteSet, hiddenSet);
  }
</script>

<div class="flex flex-col gap-2.5" data-testid="provider-models-section">
  <div class="flex flex-wrap items-center justify-between gap-2">
    <div class="flex flex-wrap items-center gap-2">
      {#if showFilter}
        <input
          type="search"
          class="field !h-7 w-44 text-xs"
          placeholder={i18n.t("providers.models.filterPlaceholder")}
          aria-label={i18n.t("providers.models.filter")}
          spellcheck="false"
          bind:value={filter}
        />
      {/if}
      <span class="text-xs text-muted">
        {i18n.count("providers.models.count", models.length)}
        {#if favoriteCount > 0} · {i18n.t("providers.models.favorites", { count: favoriteCount })}{/if}
        {#if hiddenCount > 0} · {i18n.t("providers.models.hidden", { count: hiddenCount })}{/if}
      </span>
      {#if builtInModels.length > 0}
        <button
          type="button"
          class="btn btn-sm btn-ghost !h-6 text-2xs text-muted"
          onclick={() => onHiddenModelsChange(nextHiddenModelsForBulkToggle(models, hiddenModels))}
        >
          {allBuiltInHidden ? i18n.t("providers.models.showAll") : i18n.t("providers.models.hideAll")}
        </button>
      {/if}
    </div>

    <div class="flex items-center gap-1.5">
      <button
        type="button"
        class="btn btn-sm btn-ghost !h-7 text-xs"
        disabled={refreshing || !canRefresh}
        data-testid="refresh-models-btn"
        onclick={() => void onRefreshModels()}
      >
        <Icon name="refresh" size={12} />{refreshing ? i18n.t("providers.models.refreshing") : i18n.t("providerSetup.models")}
      </button>
      {#if !isAdding}
        <button
          type="button"
          class="btn btn-sm !h-7 text-xs"
          data-testid="add-custom-model-toggle"
          onclick={() => {
            isAdding = true;
            error = null;
          }}
        >
          <Icon name="plus" size={12} />{i18n.t("providers.models.add")}
        </button>
      {/if}
    </div>
  </div>

  {#if isAdding}
    <form
      class="flex flex-wrap items-center gap-2 rounded-lg border border-line bg-surface-2 p-2"
      onsubmit={(e) => {
        e.preventDefault();
        handleAdd();
      }}
    >
      <input
        type="text"
        class="field !h-7 min-w-44 flex-1 font-mono text-xs"
        dir="ltr"
        placeholder={meta?.customModelPlaceholder ?? "model-id"}
        aria-label={i18n.t("providers.models.customId")}
        spellcheck="false"
        bind:value={draftSlug}
        data-testid="custom-model-input"
      />
      <button type="submit" class="btn btn-sm btn-primary !h-7" data-testid="custom-model-submit">{i18n.t("common.add")}</button>
      <button
        type="button"
        class="btn btn-sm btn-ghost !h-7"
        onclick={() => {
          isAdding = false;
          draftSlug = "";
          error = null;
        }}
      >
        {i18n.t("common.cancel")}
      </button>
    </form>
  {/if}

  {#if error}
    <p class="text-xs text-danger" role="alert">{error}</p>
  {/if}

  {#if visibleModels.length === 0}
    <p class="rounded-lg border border-dashed border-line px-3 py-3 text-xs text-muted">
      {isFiltering
        ? i18n.t("providers.models.noMatch")
        : i18n.t("providers.models.empty")}
    </p>
  {:else}
    <div class="max-h-60 overflow-y-auto rounded-lg border border-line divide-y divide-line">
      {#each visibleModels as model, index (`${instanceId}:${model.slug}`)}
        {@const group = modelGroupOf(model, favoriteSet, hiddenSet)}
        {@const isFav = group === "favorite"}
        {@const isHid = group === "hidden"}
        {@const prev = displayModels[displayModels.indexOf(model) - 1]}
        {@const next = displayModels[displayModels.indexOf(model) + 1]}
        {@const canUp = !isFiltering && !isHid && prev !== undefined && modelGroupOf(prev, favoriteSet, hiddenSet) === group}
        {@const canDown = !isFiltering && !isHid && next !== undefined && modelGroupOf(next, favoriteSet, hiddenSet) === group}

        {#if startsGroup(index, model) && ((favoriteCount > 0 && group === "favorite") || (favoriteCount > 0 && group === "visible") || group === "hidden")}
          <div class="bg-surface-2/60 px-2.5 py-1 text-2xs font-medium text-faint">
            {group === "favorite" ? i18n.t("providers.models.group.favorite") : group === "hidden" ? i18n.t("providers.models.group.hidden") : i18n.t("providers.models.group.all")}
          </div>
        {/if}

        <div
          class="flex items-center gap-2 px-2.5 py-1.5 text-xs hover:bg-hover {isHid ? 'opacity-55' : ''}"
          data-model-slug={model.slug}
        >
          <button
            type="button"
            class="icon-btn !size-6 {isFav ? 'text-warn' : 'text-faint hover:text-fg'}"
            aria-label={isFav ? i18n.t("providers.models.unfavorite", { model: model.name }) : i18n.t("providers.models.favorite", { model: model.name })}
            aria-pressed={isFav}
            onclick={() => onToggleFavorite(model.slug)}
          >
            <svg width="12" height="12" viewBox="0 0 24 24" fill={isFav ? "currentColor" : "none"} stroke="currentColor" stroke-width="2" aria-hidden="true">
              <polygon points="12 2 15.09 8.26 22 9.27 17 14.14 18.18 21.02 12 17.77 5.82 21.02 7 14.14 2 9.27 8.91 8.26 12 2" />
            </svg>
          </button>

          <span class="min-w-0 flex-1 truncate font-mono text-xs text-fg">{model.slug}</span>

          {#if model.isCustom}
            <span class="chip !h-5 text-2xs text-muted">{i18n.t("usage.source.custom")}</span>
          {/if}

          {#if !isHid && !isFiltering}
            <button
              type="button"
              class="icon-btn !size-6"
              disabled={!canUp}
              aria-label={i18n.t("providers.models.moveUp", { model: model.name })}
              onclick={() => handleMove(model.slug, -1)}
            >
              <Icon name="arrowUp" size={11} />
            </button>
            <button
              type="button"
              class="icon-btn !size-6"
              disabled={!canDown}
              aria-label={i18n.t("providers.models.moveDown", { model: model.name })}
              onclick={() => handleMove(model.slug, 1)}
            >
              <Icon name="arrowDown" size={11} />
            </button>
          {/if}

          {#if model.isCustom}
            <button
              type="button"
              class="icon-btn !size-6 text-muted hover:text-danger"
              aria-label={i18n.t("providers.models.removeCustom", { model: model.slug })}
              onclick={() => handleRemove(model.slug)}
            >
              <Icon name="x" size={12} />
            </button>
          {:else}
            <button
              type="button"
              role="switch"
              aria-checked={!isHid}
              aria-label={i18n.t("providers.models.show", { model: model.name })}
              class="relative inline-flex h-4 w-7 shrink-0 items-center rounded-full transition-colors {!isHid ? 'bg-accent' : 'bg-raised ring-1 ring-border'}"
              onclick={() => handleSetHidden(model.slug, !isHid)}
            >
              <span class="block size-3 rounded-full bg-white shadow transition-transform {!isHid ? 'translate-x-3.5' : 'translate-x-0.5'}"></span>
            </button>
          {/if}
        </div>
      {/each}
    </div>
  {/if}
</div>
