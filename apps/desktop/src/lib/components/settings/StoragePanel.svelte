<!--
  @component
  Settings → Storage: how much space each part of what Tamma keeps takes, with the total on
  top. Sizes are measured in the background and cached; the page shows the last measurement
  at once and polls while a new one runs, so it never waits on a walk of big folders.
  Expendable rows offer Clear: the preview of what goes (and how much) is shown first, and only
  the confirmation runs it, naming that preview so nothing it didn't list is removed. Kept rows (the event store, kept attachments, worktrees of running
  work) have no Clear button.
-->
<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import { formatWorktreeSize } from "../../inspect/pr";
  import { toTransportError } from "../../ipc/transport";
  import {
    groupRows,
    parseClearPlan,
    parseCleared,
    parseStorageState,
    storageKey,
    type ClearPlan,
    type StorageRow,
    type StorageSection,
    type StorageState,
  } from "../../settings/storage";
  import { daemon } from "../../stores/daemon.svelte";
  import Icon from "../primitives/Icon.svelte";

  /** How often the page asks again while a measurement runs. */
  const POLL_MS = 2000;
  /** Paths listed in a confirmation before "and N more". */
  const SHOWN_PATHS = 5;
  /** Event kinds listed before "Show all". */
  const SHOWN_FAMILIES = 8;

  let view = $state<StorageState | null>(null);
  let loadError = $state(false);
  let poll: ReturnType<typeof setTimeout> | null = null;
  let gone = false;
  let allFamilies = $state(false);

  /** The row whose Clear was pressed: its preview, then the confirmation. */
  interface Pending {
    key: string;
    title: string;
    plan: ClearPlan | null;
    busy: "checking" | "clearing" | null;
    error: string | null;
  }
  let pending = $state<Pending | null>(null);
  let freed = $state<{ key: string; bytes: number; failed: number } | null>(null);

  const size = (bytes: number) => formatWorktreeSize(bytes) ?? "0 B";
  const count = (value: number) => new Intl.NumberFormat(i18n.locale === "ar" ? "ar-u-nu-latn" : "en-US").format(value);
  const rowKey = (section: string, row: string) => `${section}/${row}`;

  function when(iso: string): string {
    return new Date(iso).toLocaleString(i18n.locale === "ar" ? "ar-u-nu-latn" : "en-GB", { dateStyle: "medium", timeStyle: "short" });
  }

  function label(kind: "section" | "about" | "kind" | "note" | "field", id: string): string {
    const key = storageKey(kind, id);
    return key ? i18n.t(key) : id;
  }

  function rowTitle(row: StorageRow): string {
    const kind = label("kind", row.kind);
    return row.label && row.group === null ? `${kind} · ${row.label}` : (row.label ?? kind);
  }

  function schedule(): void {
    if (gone) return;
    clearTimeout(poll ?? undefined);
    poll = setTimeout(() => {
      poll = null;
      void load();
    }, POLL_MS);
  }

  async function load(): Promise<void> {
    try {
      view = parseStorageState(await daemon.call({ op: "storage_report" }));
      loadError = false;
    } catch {
      loadError = true;
      return;
    }
    if (view.measuring) schedule();
  }

  async function refresh(): Promise<void> {
    try {
      await daemon.call({ op: "storage_refresh" });
      view = { report: view?.report ?? null, measuring: true };
      loadError = false;
      schedule();
    } catch {
      loadError = true;
    }
  }

  function refusal(e: unknown, path: string | null = null): string {
    const code = toTransportError(e).code;
    if (code === "STORAGE.ACTIVE") return i18n.t("storage.error.active");
    if (code === "STORAGE.NOT_CLEARABLE") return i18n.t("storage.error.notClearable");
    if (code === "STORAGE.UNSAVED") return i18n.t("storage.error.unsaved", { path: path ?? "" });
    if (code === "STORAGE.UNREADABLE") return i18n.t("storage.error.unreadable", { path: path ?? "" });
    if (code === "STORAGE.PREVIEW_EXPIRED") return i18n.t("storage.error.expired");
    return i18n.t("storage.error.clear");
  }

  async function preview(section: StorageSection, row: StorageRow): Promise<void> {
    const key = rowKey(section.id, row.id);
    freed = null;
    pending = { key, title: rowTitle(row), plan: null, busy: "checking", error: null };
    try {
      const plan = parseClearPlan(await daemon.call({ op: "storage_clear_preview", section: section.id, row: row.id }));
      if (pending?.key === key) pending = { ...pending, plan, busy: null };
    } catch (e) {
      if (pending?.key === key) pending = { ...pending, busy: null, error: refusal(e, row.path) };
    }
  }

  async function confirm(section: string, row: string, shown: Pending, plan: ClearPlan): Promise<void> {
    const key = shown.key;
    pending = { ...shown, busy: "clearing", error: null };
    try {
      // The token binds the clear to this preview: only what it listed may go.
      const done = parseCleared(await daemon.call({ op: "storage_clear", section, row, token: plan.token }));
      if (pending?.key === key) pending = null;
      freed = { key, bytes: done.bytesFreed, failed: done.itemsFailed };
      // The clear starts a new measurement; follow it.
      view = view ? { ...view, measuring: true } : view;
      schedule();
    } catch (e) {
      if (pending?.key === key) pending = { ...pending, busy: null, error: refusal(e, plan.paths[0] ?? null) };
    }
  }

  $effect(() => {
    untrack(() => void load());
  });

  onDestroy(() => {
    gone = true;
    clearTimeout(poll ?? undefined);
  });
</script>

<div class="mx-auto flex max-w-[44rem] flex-col gap-4 px-6 pb-6 text-xs" data-testid="storage-panel">
  <section class="card flex flex-wrap items-center justify-between gap-3 p-4" data-testid="storage-total">
    <div class="min-w-0">
      {#if view?.report}
        <p class="text-base font-semibold text-fg">{i18n.t("storage.total", { size: size(view.report.totalBytes) })}</p>
        <p class="mt-0.5 text-muted" data-testid="storage-measured-at">
          {i18n.t("storage.measuredAt", { time: when(view.report.measuredAt) })}{#if view.measuring} · {i18n.t("storage.measuring")}{/if}
        </p>
      {:else if loadError}
        <p class="text-danger" role="alert">{i18n.t("storage.loadError")}</p>
      {:else}
        <p class="text-muted" role="status">{i18n.t("storage.firstMeasure")}</p>
      {/if}
    </div>
    <button
      type="button"
      class="btn btn-sm btn-ghost shrink-0"
      disabled={view?.measuring ?? false}
      data-testid="storage-refresh"
      onclick={() => void refresh()}
    >
      <Icon name="refresh" size={12} />{view?.measuring ? i18n.t("storage.measuring") : i18n.t("storage.refresh")}
    </button>
  </section>
  {#if view?.report && loadError}
    <p class="rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-danger" role="alert">{i18n.t("storage.loadError")}</p>
  {/if}

  {#each view?.report?.sections ?? [] as section (section.id)}
    <section class="card flex flex-col gap-3 p-4" data-testid="storage-section-{section.id}" data-status={section.status}>
      <div class="flex items-start justify-between gap-3">
        <div class="min-w-0">
          <h3 class="text-[13px] font-semibold text-fg">{label("section", section.id)}</h3>
          {#if storageKey("about", section.id)}
            <p class="mt-0.5 text-muted">{label("about", section.id)}</p>
          {/if}
        </div>
        {#if section.status === "measured"}
          <span class="shrink-0 font-mono text-[13px] font-medium text-fg" dir="ltr" data-testid="storage-section-size">{size(section.bytes)}</span>
        {:else if section.status === "planned"}
          <span class="chip !h-5 shrink-0 text-2xs text-muted">{i18n.t("storage.planned")}</span>
        {/if}
      </div>

      {#if section.keptForever}
        <p class="flex gap-2 rounded-lg bg-surface-2 px-3 py-2 leading-relaxed text-muted" data-testid="storage-kept-forever">
          <Icon name="shield" size={13} class="mt-0.5 shrink-0" />{i18n.t("storage.keptForever")}
        </p>
      {/if}

      {#if section.status === "unavailable"}
        <p class="text-muted">{i18n.t("storage.unavailable")}</p>
      {:else if section.status === "planned"}
        <div data-testid="storage-planned-fields">
          <p class="text-muted">{i18n.t("storage.plannedBody")}</p>
          <ul class="mt-1.5 flex flex-wrap gap-1.5">
            {#each section.plannedFields as field (field)}
              <li class="chip !h-5 text-2xs text-muted">{label("field", field)}</li>
            {/each}
          </ul>
        </div>
      {/if}

      {#if section.events}
        {@const ev = section.events}
        <dl class="grid grid-cols-3 gap-2" data-testid="storage-event-stats">
          <div class="rounded-lg bg-surface-2/60 px-3 py-2">
            <dt class="text-muted">{i18n.t("storage.events.events")}</dt>
            <dd class="mt-0.5 font-medium text-fg">{count(ev.events)}</dd>
          </div>
          <div class="rounded-lg bg-surface-2/60 px-3 py-2">
            <dt class="text-muted">{i18n.t("storage.events.days7")}</dt>
            <dd class="mt-0.5 font-medium text-fg">{i18n.t("storage.events.growth", { count: count(ev.days7.events), size: size(ev.days7.bytes) })}</dd>
          </div>
          <div class="rounded-lg bg-surface-2/60 px-3 py-2">
            <dt class="text-muted">{i18n.t("storage.events.days30")}</dt>
            <dd class="mt-0.5 font-medium text-fg">{i18n.t("storage.events.growth", { count: count(ev.days30.events), size: size(ev.days30.bytes) })}</dd>
          </div>
        </dl>
        {#if ev.families.length > 0}
          <table class="w-full text-start" data-testid="storage-event-families">
            <caption class="pb-1 text-start font-medium text-fg">{i18n.t("storage.events.families")}</caption>
            <thead>
              <tr class="text-muted">
                <th scope="col" class="py-1 text-start font-normal">{i18n.t("storage.events.family")}</th>
                <th scope="col" class="py-1 text-end font-normal">{i18n.t("storage.events.events")}</th>
                <th scope="col" class="py-1 text-end font-normal">{i18n.t("storage.events.size")}</th>
              </tr>
            </thead>
            <tbody class="divide-y divide-line">
              {#each allFamilies ? ev.families : ev.families.slice(0, SHOWN_FAMILIES) as fam (fam.family)}
                <tr>
                  <td class="py-1 font-mono text-2xs" dir="ltr">{fam.family}</td>
                  <td class="py-1 text-end">{count(fam.events)}</td>
                  <td class="py-1 text-end font-mono" dir="ltr">{size(fam.bytes)}</td>
                </tr>
              {/each}
            </tbody>
          </table>
          {#if ev.families.length > SHOWN_FAMILIES}
            <button type="button" class="btn btn-sm btn-ghost self-start" data-testid="storage-families-toggle" onclick={() => (allFamilies = !allFamilies)}>
              {allFamilies ? i18n.t("storage.events.showFewer") : i18n.t("storage.events.showAll", { count: count(ev.families.length) })}
            </button>
          {/if}
        {/if}
      {/if}

      {#if section.rows.length > 0}
        {#each groupRows(section.rows) as g (g.group ?? "")}
          {#if g.group}
            <h4 class="mt-1 font-medium text-fg">{g.group}</h4>
          {/if}
          <ul class="divide-y divide-line rounded-lg border border-line bg-surface-2/40">
            {#each g.rows as row (row.id)}
              {@const key = rowKey(section.id, row.id)}
              {@const title = rowTitle(row)}
              <li class="flex flex-col gap-2 px-3 py-2.5" data-testid="storage-row-{key}" data-durable={row.durable}>
                <div class="flex flex-wrap items-center justify-between gap-2">
                  <div class="flex min-w-0 flex-col">
                    <span class="flex flex-wrap items-center gap-1.5">
                      <span class="font-medium text-fg">{title}</span>
                      {#if row.note}
                        <span class="chip !h-5 text-2xs {row.note === 'run_active' ? 'text-warn' : 'text-muted'}" data-testid="storage-note">{label("note", row.note)}</span>
                      {/if}
                    </span>
                    {#if row.path}
                      <span class="truncate font-mono text-2xs text-muted" dir="ltr" title={row.path}>{row.path}</span>
                    {/if}
                  </div>
                  <div class="flex shrink-0 items-center gap-2">
                    <span class="font-mono text-fg" dir="ltr">{size(row.bytes)}</span>
                    {#if row.clearAction}
                      <button
                        type="button"
                        class="btn btn-sm btn-ghost"
                        aria-label={i18n.t("storage.clearRow", { what: title })}
                        disabled={pending?.key === key && pending.busy !== null}
                        data-testid="storage-clear"
                        onclick={() => void preview(section, row)}
                      >
                        {pending?.key === key && pending.busy === "checking" ? i18n.t("storage.checking") : i18n.t("storage.clear")}
                      </button>
                    {:else}
                      <span class="chip !h-5 text-2xs text-muted">{i18n.t("storage.kept")}</span>
                    {/if}
                  </div>
                </div>

                {#if freed?.key === key}
                  {#if freed.failed > 0}
                    <p class="text-warn" role="status" data-testid="storage-freed">{i18n.t("storage.clearedPartly", { size: size(freed.bytes), count: count(freed.failed) })}</p>
                  {:else}
                    <p class="text-ok" role="status" data-testid="storage-freed">{i18n.t("storage.cleared", { size: size(freed.bytes) })}</p>
                  {/if}
                {/if}

                {#if pending?.key === key && pending.busy !== "checking"}
                  {#if pending.error}
                    <p class="rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-danger" role="alert" data-testid="storage-clear-error">{pending.error}</p>
                  {:else if pending.plan && pending.plan.paths.length === 0}
                    <div class="flex items-center justify-between gap-2 rounded-lg bg-surface-2 px-3 py-2" role="status" data-testid="storage-nothing">
                      <p class="text-muted">{i18n.t("storage.confirm.nothing")}</p>
                      <button type="button" class="btn btn-sm btn-ghost shrink-0" onclick={() => (pending = null)}>{i18n.t("common.close")}</button>
                    </div>
                  {:else if pending.plan}
                    {@const plan = pending.plan}
                    {@const shown = pending}
                    <div class="flex flex-col gap-2 rounded-lg border border-warn/40 bg-warn/10 px-3 py-2" role="alert" data-testid="storage-confirm">
                      <p class="font-medium text-fg">{i18n.t("storage.confirm.title", { what: pending.title })}</p>
                      {#if plan.unfinished}
                        <p class="text-fg" data-testid="storage-confirm-unfinished">{i18n.t("storage.confirm.unfinished")}</p>
                      {/if}
                      <p class="text-muted">{i18n.t("storage.confirm.body", { size: size(plan.bytes), files: count(plan.files) })}</p>
                      <ul class="flex flex-col gap-0.5" data-testid="storage-confirm-paths">
                        {#each plan.paths.slice(0, SHOWN_PATHS) as path (path)}
                          <li class="truncate font-mono text-2xs" dir="ltr" title={path}>{path}</li>
                        {/each}
                        {#if plan.paths.length > SHOWN_PATHS}
                          <li class="text-muted">{i18n.t("storage.confirm.more", { count: count(plan.paths.length - SHOWN_PATHS) })}</li>
                        {/if}
                      </ul>
                      {#if plan.ignored.length > 0}
                        <p class="text-fg" data-testid="storage-confirm-ignored">
                          {i18n.t("storage.confirm.ignored")}
                          <bdi class="font-mono text-2xs" dir="ltr">{plan.ignored.slice(0, SHOWN_PATHS).join(", ")}</bdi>
                          {#if plan.ignoredTotal > SHOWN_PATHS}{i18n.t("storage.confirm.more", { count: count(plan.ignoredTotal - SHOWN_PATHS) })}{/if}
                        </p>
                      {/if}
                      <div class="flex justify-end gap-2">
                        <button type="button" class="btn btn-sm btn-ghost" disabled={pending.busy === "clearing"} data-testid="storage-confirm-cancel" onclick={() => (pending = null)}>
                          {i18n.t("common.cancel")}
                        </button>
                        <button
                          type="button"
                          class="btn btn-sm btn-danger"
                          disabled={pending.busy === "clearing"}
                          data-testid="storage-confirm-go"
                          onclick={() => void confirm(section.id, row.id, shown, plan)}
                        >
                          {pending.busy === "clearing" ? i18n.t("storage.clearing") : i18n.t("storage.confirm.go", { size: size(plan.bytes) })}
                        </button>
                      </div>
                    </div>
                  {/if}
                {/if}
              </li>
            {/each}
          </ul>
        {/each}
      {/if}
    </section>
  {/each}
</div>
