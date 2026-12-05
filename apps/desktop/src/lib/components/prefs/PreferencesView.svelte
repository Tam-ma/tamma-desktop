<!--
  Preferences (D6-6): language (English LTR / Arabic RTL — syncs
  `<html lang dir>` and Lawh frames' `data-lawh-lang`), screen-reader
  verbosity (quiet / standard / verbose) with a live preview of each level on
  a scripted event set (AC13), theme, and the Tamma AI mode (Wave 14C).
-->
<script lang="ts">
  import { ANNOUNCE_FAMILIES, announcer, VERBOSITIES, type AnnounceFamily, type Verbosity } from "../../a11y/announcer.svelte";
  import { i18n, type Locale } from "../../i18n/i18n.svelte";
  import { ui, type ThemePref } from "../../stores/ui.svelte";
  import { onMount } from "svelte";
  import { daemon } from "../../stores/daemon.svelte";
  let keepRunning = $state(false);
  let loaded = $state(false);
  onMount(() => {
    if (daemon.connection.native) void daemon.request("shell_info", {}).then(info => {
      keepRunning = info.closeBehavior === "background";
      loaded = true;
    }).catch(() => {});
  });
  async function setBackground(checkbox: HTMLInputElement): Promise<void> {
    loaded = false;
    try {
      keepRunning = await daemon.request("set_close_behavior", {behavior: checkbox.checked ? "background" : "quit"}) === "background";
    } catch { ui.notice = {level: "error", message: i18n.t("app.settingError")}; }
    finally {
      checkbox.checked = keepRunning;
      loaded = true;
    }
  }
  import Icon from "../primitives/Icon.svelte";
  import Toggle from "../primitives/Toggle.svelte";

  // Settings shows this one page at a time; without `page` it keeps the older two-way split.
  let { notifications = false, page = undefined }: { notifications?: boolean; page?: "theme" | "window" | "notifications" } = $props();
  const showNotifications = $derived(page === undefined ? notifications : page === "notifications");
  const showTheme = $derived(page === undefined ? !notifications : page === "theme");
  const showWindow = $derived(page === undefined ? !notifications : page === "window");

  const SAMPLE: Record<AnnounceFamily, Record<string, string | number>> = {
    workflow: { name: "tamma-desktop", status: "running" },
    phase: { name: "Plan", phase: "in-review" },
    decision: { title: "Approve CSP change", state: "pending" },
    escalation: { title: "Force-push to PR branch", state: "pending" },
    provider_switch: { from: "codex-pro", to: "claude-max", reason: "recovered" },
    failover: { from: "claude-max", to: "codex-pro", reason: "exhausted" },
    quota: { account: "Claude Max", pct: 90 },
    transport: { state: "connected" },
    policy: { old: 75, new: 82, surface: "status-bar" },
    reversible: { action: "Snooze", target: "Approve CSP change", until: "16:02" },
    error: { message: "account health probe failed: token expired" },
  };
  let previewLevel = $state<Verbosity>(announcer.verbosity);
  const THEMES: ThemePref[] = ["system", "light", "dark", "high-contrast"];
  const autoOpenHint = $derived.by(() => {
    const triggers = ["decision", "diff"];
    if (i18n.browserEnabled) triggers.push("preview");
    if (i18n.simulatorEnabled) triggers.push("simulator");
    const list =
      triggers.length === 2
        ? `${triggers[0]} or ${triggers[1]}`
        : `${triggers.slice(0, -1).join(", ")} or ${triggers.at(-1)}`;
    return `When there is a new ${list} to look at. Never in focus mode.`;
  });

  function firePreview(): void {
    const prev = announcer.verbosity;
    announcer.verbosity = previewLevel;
    announcer.announce("decision", SAMPLE.decision);
    announcer.verbosity = prev;
  }
</script>

<div class="mx-auto flex max-w-[44rem] flex-col gap-4 {page === undefined ? 'p-6' : 'px-6 pb-6'}" data-testid="preferences">
  {#if !showNotifications}
  {#if showWindow && daemon.connection.native}
    <label class="card flex cursor-pointer items-center gap-3 p-4 text-[13px] font-medium">
      <input type="checkbox" class="size-4 accent-[var(--color-accent)]" data-testid="prefs-keep-running" checked={keepRunning} disabled={!loaded} onchange={(e) => void setBackground(e.currentTarget)} />
      {i18n.t("app.keepOnClose")}
    </label>
  {/if}
  {#if page === "window"}
    <section class="card px-4 py-2.5" data-testid="prefs-panels">
      <Toggle testId="toggle-auto-open" label="Open the side panel by itself" hint={autoOpenHint} checked={ui.autoOpen} onchange={(v) => ui.setAutoOpen(v)} />
    </section>
    <section class="card flex items-center justify-between gap-4 p-4">
      <span class="text-[13px]">Go through the first-run setup again</span>
      <button type="button" class="btn btn-sm" onclick={() => ui.openView("welcome")} data-testid="prefs-rerun-welcome"><Icon name="sparkles" size={13} />{i18n.t("palette.welcome")}</button>
    </section>
  {/if}
  {#if showTheme}
  <section class="card flex flex-col gap-2.5 p-4" aria-labelledby="prefs-theme">
    <h2 id="prefs-theme" class="text-[13px] font-semibold">{i18n.t("prefs.theme")}</h2>
    <div class="seg self-start" role="radiogroup" aria-label={i18n.t("prefs.theme")}>
      {#each THEMES as th (th)}
        <button type="button" role="radio" aria-checked={ui.theme === th} onclick={() => ui.setTheme(th)} data-testid="prefs-theme-{th}">{i18n.t(`prefs.theme.${th}`)}</button>
      {/each}
    </div>
    {#if page === undefined}<button type="button" class="btn btn-sm btn-ghost self-start" onclick={() => ui.openView("welcome")} data-testid="prefs-rerun-welcome-footer"><Icon name="sparkles" size={13} />{i18n.t("palette.welcome")}</button>{/if}
  </section>

  <section class="card flex flex-col gap-2.5 p-4" aria-labelledby="prefs-lang">
    <h2 id="prefs-lang" class="text-[13px] font-semibold">{i18n.t("prefs.language")}</h2>
    <p class="text-xs text-muted">{i18n.t("prefs.languageBody")}</p>
    <div class="seg self-start" role="radiogroup" aria-label={i18n.t("prefs.language")}>
      {#each i18n.availableLocales as l (l)}
        <button type="button" role="radio" aria-checked={i18n.locale === l} lang={l} onclick={() => i18n.setLocale(l as Locale)} data-testid="locale-{l}">{i18n.t(`prefs.lang.${l}`)}</button>
      {/each}
    </div>
    <p class="text-2xs text-faint">{i18n.t("prefs.direction", { dir: i18n.dir.toUpperCase() })}</p>
  </section>
  {/if}

  {:else}
  <section class="card flex flex-col gap-2.5 p-4" aria-labelledby="prefs-sr">
    <h2 id="prefs-sr" class="text-[13px] font-semibold">{i18n.t("prefs.verbosity")}</h2>
    <p class="text-xs text-muted">{i18n.t("prefs.verbosityBody")}</p>
    <div class="seg self-start" role="radiogroup" aria-label={i18n.t("prefs.verbosity")}>
      {#each VERBOSITIES as v (v)}
        <button type="button" role="radio" aria-checked={announcer.verbosity === v} onclick={() => { announcer.setVerbosity(v); previewLevel = v; }} data-testid="verbosity-{v}">{i18n.t(`prefs.verbosity.${v}`)}</button>
      {/each}
    </div>
    <div class="mt-2 max-h-64 overflow-auto">
      <table class="w-full text-start text-2xs" data-testid="verbosity-preview">
        <caption class="mb-1 text-start text-muted">{i18n.t("prefs.previewCaption")}</caption>
        <thead><tr><th scope="col" class="py-1 pe-2 text-start font-medium">{i18n.t("prefs.family")}</th>{#each VERBOSITIES as v (v)}
<th scope="col" class="py-1 pe-2 text-start font-medium">{i18n.t(`prefs.verbosity.${v}`)}</th>{/each}</tr></thead>
        <tbody>
          {#each ANNOUNCE_FAMILIES as f (f)}
            <tr class="border-t border-line align-top">
              <th scope="row" class="py-1 pe-2 text-start font-mono font-normal text-muted">{f}</th>
              {#each VERBOSITIES as v (v)}
                {@const text = announcer.render(f, SAMPLE[f], v)}
                <td class="py-1 pe-2 {text ? '' : 'text-faint'}">{text || i18n.t("prefs.silent")}</td>
              {/each}
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    <div class="flex items-center gap-2">
      <select class="field !h-7 !w-auto" bind:value={previewLevel} aria-label={i18n.t("prefs.previewLevel")} data-testid="prefs-preview-level">
        {#each VERBOSITIES as v (v)}
<option value={v}>{i18n.t(`prefs.verbosity.${v}`)}</option>{/each}
      </select>
      <button type="button" class="btn btn-sm" onclick={firePreview} data-testid="verbosity-fire"><Icon name="play" size={13} />{i18n.t("prefs.firePreview")}</button>
    </div>
  </section>
  {/if}
</div>
