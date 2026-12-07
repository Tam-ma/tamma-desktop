<!--
  Links to the privacy policy, terms and the "your data" page. Each one opens in the system
  browser through the host's checked external-link command (never inside the app window).
  `place` names where the row sits, so each placement has its own test ids.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { LEGAL_LINKS, type LegalLinkId } from "../../legal/links";
  import { openExternal } from "../../shell/open-external";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";

  let { links, place, class: className = "" }: { links: readonly LegalLinkId[]; place: string; class?: string } = $props();

  function open(event: MouseEvent, url: string): void {
    // Handled here, so the app-wide new-window handler does not open it a second time.
    event.preventDefault();
    void openExternal(url).catch(() => {
      ui.notice = { level: "error", message: i18n.t("external.failed") };
    });
  }
</script>

<ul class={`flex flex-wrap items-center gap-x-3 gap-y-1 text-xs ${className}`} aria-label={i18n.t("legal.links")} data-testid={`legal-links-${place}`}>
  {#each links as id (id)}
    {@const link = LEGAL_LINKS[id]}
    <li>
      <a
        class="inline-flex items-center gap-1 text-accent underline underline-offset-2"
        href={link.url}
        target="_blank"
        rel="noopener noreferrer"
        title={i18n.t("legal.opensInBrowser")}
        onclick={(e) => open(e, link.url)}
        data-testid={`legal-${id}-${place}`}
      >
        {i18n.t(link.label)}<Icon name="external" size={11} class="shrink-0" />
      </a>
    </li>
  {/each}
</ul>
