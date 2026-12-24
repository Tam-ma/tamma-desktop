<!--
  Windows / Linux window buttons (visual system §6.2): minimize, maximize or
  restore, close. Each is a 46 × 40 px real button in tab order. Close raises a
  normal close request through the window controller, so the host can still ask
  about running agents; it never destroys the window or exits the app.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { windowChrome } from "../../shell/window-chrome.svelte";
  import { ui } from "../../stores/ui.svelte";

  // Windows and Linux keep these buttons in the window's top-right corner in
  // every language. Right-to-left, the bar they belong to starts at that corner
  // instead of ending there, so they are pinned and the bar leaves room.
  const pinned = $derived(i18n.dir === "rtl");

  function run(action: () => Promise<void>): void {
    action().catch((e: unknown) => {
      ui.notice = { level: "error", message: e instanceof Error ? e.message : String(e) };
    });
  }
</script>

{#if windowChrome.customControls}
  <div class="window-controls" class:window-controls-pinned={pinned} role="group" aria-label={i18n.t("window.controls")} data-testid="window-controls" dir="ltr">
    <button type="button" class="wc-btn" aria-label={i18n.t("window.minimize")} title={i18n.t("window.minimize")} data-testid="window-minimize" onclick={() => run(() => windowChrome.minimize())}>
      <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true"><path d="M0 5h10" /></svg>
    </button>
    <button
      type="button"
      class="wc-btn"
      aria-label={windowChrome.maximized ? i18n.t("window.restore") : i18n.t("window.maximize")}
      title={windowChrome.maximized ? i18n.t("window.restore") : i18n.t("window.maximize")}
      data-testid="window-maximize"
      data-maximized={windowChrome.maximized}
      onclick={() => run(() => windowChrome.toggleMaximize())}
    >
      {#if windowChrome.maximized}
        <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true" data-glyph="restore"><path d="M2.5 2.5v-2h7v7h-2" /><rect x="0.5" y="2.5" width="7" height="7" /></svg>
      {:else}
        <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true" data-glyph="maximize"><rect x="0.5" y="0.5" width="9" height="9" /></svg>
      {/if}
    </button>
    <button type="button" class="wc-btn wc-close" aria-label={i18n.t("common.close")} title={i18n.t("common.close")} data-testid="window-close" onclick={() => run(() => windowChrome.close())}>
      <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true"><path d="M0 0l10 10M10 0L0 10" /></svg>
    </button>
  </div>
{/if}

<style>
  .window-controls {
    display: flex;
    align-self: stretch;
    flex-shrink: 0;
  }
  .window-controls-pinned {
    position: fixed;
    top: 0;
    right: 0;
    z-index: 30;
  }
  .wc-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 46px;
    height: var(--titlebar-height);
    color: var(--color-muted);
    cursor: default;
    transition:
      background var(--duration-fast) ease,
      color var(--duration-fast) ease;
  }
  .wc-btn svg {
    fill: none;
    stroke: currentColor;
    stroke-width: 1;
    shape-rendering: crispEdges;
  }
  .wc-btn:hover {
    background: var(--color-active);
    color: var(--color-fg);
  }
  .wc-btn:active {
    background: var(--color-raised);
  }
  .wc-close:hover,
  .wc-close:active {
    background: var(--color-close);
    color: var(--color-on-close);
  }
  /* The buttons sit flush with the window edge, so the ring is drawn inside. */
  .wc-btn:focus-visible {
    outline-offset: -3px;
    color: var(--color-fg);
  }
</style>
