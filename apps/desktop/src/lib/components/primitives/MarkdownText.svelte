<!--
  Reusable sanitized Markdown view for chat replies and review panels.
  Renders through `renderMarkdown` (marked + strict DOMPurify allowlist) and
  intercepts every link click behind an explicit external-browser confirmation.
-->
<script lang="ts">
  import { openExternal } from "../../shell/open-external";
  import { AlertDialog } from "bits-ui";
  import { i18n } from "../../i18n/i18n.svelte";
  import { renderMarkdown, safeExternalHref } from "../../markdown/render";
  import Icon from "./Icon.svelte";

  let {
    text,
    streaming = false,
    class: className = "",
    onLinkClick,
  }: {
    text: string;
    streaming?: boolean;
    class?: string;
    onLinkClick?: (href: string) => void;
  } = $props();

  const html = $derived(renderMarkdown(text));

  let pendingLink = $state<string | null>(null);
  let linkError = $state<string | null>(null);

  function handleClick(e: MouseEvent): void {
    if (e.type === "auxclick" && e.button !== 1) return;
    const target = e.target instanceof Element ? e.target.closest("a") : null;
    if (!target) return;
    e.preventDefault();
    const safe = safeExternalHref(target.getAttribute("href"));
    if (!safe) return;
    if (onLinkClick) {
      onLinkClick(safe);
      return;
    }
    pendingLink = safe;
    linkError = null;
  }

  async function confirmOpenLink(): Promise<void> {
    const href = pendingLink;
    if (!href) return;
    linkError = null;
    try {
      await openExternal(href);
      pendingLink = null;
    } catch (e) {
      linkError = e instanceof Error ? e.message : String(e);
    }
  }
</script>

<!-- svelte-ignore a11y_click_events_have_key_events -->
<!-- svelte-ignore a11y_no_static_element_interactions -->
<div class="md-prose text-prose break-words {className}" onclick={handleClick} onauxclick={handleClick} data-testid="markdown-content">
  {@html html}{#if streaming}<span class="ml-0.5 inline-block h-4 w-0.5 animate-pulse rounded-full bg-accent align-middle"></span>{/if}
</div>

{#if pendingLink !== null}
  <AlertDialog.Root open={true} onOpenChange={(o) => { if (!o) pendingLink = null; }}>
    <AlertDialog.Portal>
      <AlertDialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
      <AlertDialog.Content class="fixed top-1/3 left-1/2 z-50 w-[460px] max-w-[90vw] -translate-x-1/2 dialog-surface p-5" data-testid="markdown-link-dialog">
        <AlertDialog.Title class="flex items-center gap-2 text-base font-semibold">
          <Icon name="link" size={16} />{i18n.t("lawh.linkTitle")}
        </AlertDialog.Title>
        <AlertDialog.Description class="mt-2 text-sm text-muted">
          {i18n.t("chat.linkBody")}
        </AlertDialog.Description>
        <p class="mt-3 rounded-lg bg-surface-2 px-3 py-2 font-mono text-xs break-all" dir="ltr">{pendingLink}</p>
        {#if linkError}<p class="mt-2 text-xs text-danger" role="alert">{linkError}</p>{/if}
        <div class="mt-5 flex justify-end gap-2">
          <AlertDialog.Cancel class="btn">{i18n.t("common.cancel")}</AlertDialog.Cancel>
          <button data-testid="link-confirm-open" type="button" class="btn btn-primary" onclick={() => void confirmOpenLink()}>{i18n.t("lawh.linkOpen")}</button>
        </div>
      </AlertDialog.Content>
    </AlertDialog.Portal>
  </AlertDialog.Root>
{/if}
