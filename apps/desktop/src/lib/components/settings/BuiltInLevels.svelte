<!--
  Settings → Automation → Autonomy: a read-only view of what runs at the
  current automation level. The levels are Tamma's built-in ones from `built_in_levels` (per-action
  custom levels were removed); this view never changes them. Each group shows a
  count and opens to its list, and accepting documents is listed on its own.
-->
<script lang="ts">
  import { classesAt } from "../../policy/dial";
  import { daemon } from "../../stores/daemon.svelte";

  const value = $derived(daemon.state.autonomy);
  // The short dial list stands in until Tamma reports every built-in level.
  const catalog = $derived(daemon.builtInLevels.length > 0 ? daemon.builtInLevels : daemon.state.actionCatalog);
  const byLevel = (a: { at: number | null }, b: { at: number | null }) => (a.at ?? 101) - (b.at ?? 101);
  const actions = $derived(classesAt(catalog.filter((c) => c.kind !== "document"), value));
  const count = (n: number): string => `${n} ${n === 1 ? "action" : "actions"}`;
  const documents = $derived(classesAt(catalog.filter((c) => c.kind === "document"), value).sort(byLevel));
  const onItsOwn = $derived(`${documents.filter((d) => d.permitted).length} of ${documents.length} on its own`);
  const groups = $derived([
    { id: "runs", title: "Runs on its own", rows: actions.filter((c) => c.permitted).sort(byLevel) },
    { id: "asks", title: "Asks you first", rows: actions.filter((c) => !c.permitted && c.at !== null).sort(byLevel) },
    { id: "always", title: "Always asks you", rows: actions.filter((c) => c.at === null) },
  ]);
</script>

<section class="card flex flex-col gap-3 p-4" aria-labelledby="built-in-levels-title" data-testid="built-in-levels">
  <div>
    <h3 id="built-in-levels-title" class="text-[13px] font-semibold">What runs at your automation level</h3>
    <p class="mt-0.5 text-xs text-muted">Tamma's built-in levels at level {value}. Move the dial to change what runs on its own.</p>
  </div>
  {#if catalog.length === 0}
    <p class="text-xs text-muted" data-testid="built-in-levels-unavailable">The list of actions is not available until Tamma is running.</p>
  {:else}
    {#each groups as group (group.id)}
      {#if group.rows.length > 0}
        <details class="group" data-testid="built-in-levels-{group.id}">
          <summary class="flex cursor-pointer select-none items-center justify-between gap-3 text-xs" aria-label="{group.title}, {count(group.rows.length)}" data-testid="built-in-levels-{group.id}-toggle">
            <span class="font-medium">{group.title}</span>
            <span class="text-muted tabular-nums">{count(group.rows.length)}</span>
          </summary>
          {@render list(group.rows)}
        </details>
      {/if}
    {/each}
    {#if documents.length > 0}
      <details data-testid="built-in-levels-documents">
        <summary class="flex cursor-pointer select-none items-center justify-between gap-3 text-xs" aria-label="Accepting documents, {onItsOwn}" data-testid="built-in-levels-documents-toggle">
          <span class="font-medium">Accepting documents</span>
          <span class="text-muted tabular-nums">{onItsOwn}</span>
        </summary>
        {@render list(documents)}
      </details>
    {/if}
  {/if}
</section>

{#snippet list(rows: { actionClass: string; label: string; at: number | null; permitted: boolean }[])}
  <ul class="mt-1.5 divide-y divide-line rounded-md border border-line text-xs">
    {#each rows as row (row.actionClass)}
      <li class="flex items-center justify-between gap-3 px-3 py-1.5">
        <span class="min-w-0 flex-1">{row.label}</span>
        <span class="shrink-0 text-2xs text-faint tabular-nums">{row.at === null ? "always asks" : row.permitted ? `on its own from ${row.at}` : `asks below ${row.at}`}</span>
      </li>
    {/each}
  </ul>
{/snippet}
