<!--
  Lawh content frame (D10-2 via `@tamma/lawh-viewer`). The iframe is created
  only through the package's `applyFrameAttributes` (opaque origin,
  `sandbox="allow-scripts"`, exact content origin, no referrer) and
  re-asserted with `assertSandbox`. Every message is handled by the package's
  `ContentBridge` (source + "null" origin + generation + schema + rate limits).
  Appearance follows the app theme and locale (`data-lawh-mode` /
  `data-lawh-lang`). Trusted controls — outline, link confirmation, media
  lightbox, open externally — always render OUTSIDE the frame.
  `origin` pins the hosted content origin tammad reported with the signed URL
  (`lawh.hosted_view`); without it the build's `VITE_LAWH_CONTENT_ORIGIN` is used.
-->
<script lang="ts">
  import { openExternal } from "../../shell/open-external";
  import { untrack } from "svelte";
  import { AlertDialog, Dialog } from "bits-ui";
  import { CLOSED, ContentBridge, applyFrameAttributes, assertSandbox, onKey, openAt, renderMode, zoomBy, type BridgeRequest, type LightboxState, type MediaItem, type OutlineEntry } from "@tamma/lawh-viewer";
  import { i18n } from "../../i18n/i18n.svelte";
  import { contentOrigin, lawhLang, lawhMode, mediaUrl, planFrame } from "../../lawh/frame";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";

  let {
    contentUrl,
    title,
    height = "18rem",
    origin: hostedOrigin = null,
  }: { contentUrl: string | null | undefined; title: string; height?: string; origin?: string | null } = $props();

  // Hosted Lawh reports its content origin with each signed URL; otherwise the build's origin.
  const origin = $derived(hostedOrigin ? contentOrigin(hostedOrigin) : contentOrigin());
  const plan = $derived(planFrame(contentUrl, origin, title));
  const uid = $props.id();

  let frame = $state<HTMLIFrameElement | null>(null);
  let bridge: ContentBridge | null = null;
  let lastActivation: number | null = null;
  let outline = $state<OutlineEntry[]>([]);
  let dropped = $state(0);
  let pendingLink = $state<string | null>(null);
  let linkError = $state<string | null>(null);
  let media = $state<MediaItem[]>([]);
  let lightbox = $state<LightboxState>(CLOSED);

  // Mount: sandbox before src (package helper), then bind a fresh bridge generation.
  $effect(() => {
    const el = frame;
    if (!el || !plan.ok) return;
    applyFrameAttributes(el, plan.attrs);
    assertSandbox(el.getAttribute("sandbox") ?? "");
    bridge = new ContentBridge({
      frameWindow: el.contentWindow,
      now: () => Date.now(),
      lastActivation: () => lastActivation,
      onRequest: onRequest,
      post: (message) => el.contentWindow?.postMessage(message, "*"),
    });
    const b = bridge;
    untrack(() => {
      b.setAppearance(lawhMode(ui.resolvedTheme), lawhLang(i18n.locale));
      outline = [];
      media = [];
    });
    return () => {
      bridge = null;
    };
  });

  // Theme / locale bridge: re-post appearance whenever either changes.
  $effect(() => {
    const mode = lawhMode(ui.resolvedTheme);
    const lang = lawhLang(i18n.locale);
    void ui.theme;
    bridge?.setAppearance(mode, lang);
  });

  function onRequest(req: BridgeRequest): void {
    switch (req.type) {
      case "outline":
        outline = [...req.entries];
        return;
      case "link":
        pendingLink = req.href;
        linkError = null;
        return;
      case "media": {
        if (!contentUrl) return;
        const src = mediaUrl(contentUrl, req.index);
        if (!src) return;
        media = [{ kind: req.kind, src, alt: i18n.t("lawh.mediaAlt", { index: req.index + 1, title }) }];
        lightbox = openAt(media, 0, `lawh-frame-${uid}`);
        return;
      }
      default:
        return;
    }
  }

  function onMessage(e: MessageEvent): void {
    if (!bridge) return;
    const r = bridge.handle({ source: e.source, origin: e.origin, data: e.data });
    if (!r.ok && r.reason !== "SOURCE") dropped += 1;
  }

  // A click inside the opaque frame blurs our window while the iframe is active.
  function onBlur(): void {
    if (frame && document.activeElement === frame) lastActivation = Date.now();
  }

  async function openLink(): Promise<void> {
    const href = pendingLink;
    if (!href) return;
    try {
      await openExternal(href);
      pendingLink = null;
    } catch (e) {
      linkError = e instanceof Error ? e.message : String(e);
    }
  }

  function onLightboxKey(e: KeyboardEvent): void {
    const r = onKey(lightbox, e.key, media.length, i18n.dir);
    if (r.state === lightbox) return;
    e.preventDefault();
    lightbox = r.state;
    if (r.focus) document.getElementById(r.focus)?.focus();
  }

  const reasonKey = $derived(plan.ok ? null : plan.reason === "no_origin" ? "lawh.noOrigin" : plan.reason === "origin_mismatch" ? "lawh.originMismatch" : "lawh.noContent");
  const current = $derived(lightbox.open ? media[lightbox.index] : undefined);
</script>

<svelte:window onmessage={onMessage} onblur={onBlur} />

<section class="flex flex-col gap-2" aria-label={i18n.t("lawh.frameRegion", { title })} data-testid="lawh-frame-host">
  {#if plan.ok}
    <iframe bind:this={frame} id="lawh-frame-{uid}" class="w-full rounded-lg border border-line bg-bg" style:height title={title} data-testid="lawh-frame"></iframe>
    <div class="flex items-start gap-1.5 text-2xs text-muted">
      <Icon name="shield" size={12} class="mt-0.5 shrink-0" /><span class="min-w-0 flex-1">{i18n.t("lawh.sandboxNote")}</span>
      {#if dropped > 0}<span class="text-warn" data-testid="lawh-dropped">{i18n.t("lawh.dropped", { count: dropped })}</span>{/if}
    </div>
    {#if outline.length}
      <nav aria-label={i18n.t("lawh.outline")} class="rounded-lg border border-line p-2 text-xs" data-testid="lawh-outline">
        <ul>
          {#each outline as o (o.id)}
            <li style:padding-inline-start="{(o.level - 1) * 12}px" class="truncate py-0.5">{o.title}</li>
          {/each}
        </ul>
      </nav>
    {/if}
  {:else if reasonKey}
    <p class="rounded-lg border border-dashed border-line px-3 py-4 text-center text-xs text-muted" data-testid="lawh-frame-unavailable">{i18n.t(reasonKey)}</p>
  {/if}
</section>

<AlertDialog.Root open={pendingLink !== null} onOpenChange={(o) => { if (!o) pendingLink = null; }}>
  <AlertDialog.Portal>
    <AlertDialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
    <AlertDialog.Content class="fixed top-1/3 left-1/2 z-50 w-[460px] max-w-[90vw] -translate-x-1/2 dialog-surface p-5" data-testid="lawh-link-dialog">
      <AlertDialog.Title class="flex items-center gap-2 text-base font-semibold"><Icon name="link" size={16} />{i18n.t("lawh.linkTitle")}</AlertDialog.Title>
      <AlertDialog.Description class="mt-2 text-sm text-muted">{i18n.t("lawh.linkBody")}</AlertDialog.Description>
      <p class="mt-3 rounded-lg bg-surface-2 px-3 py-2 font-mono text-xs break-all" dir="ltr">{pendingLink}</p>
      {#if linkError}<p class="mt-2 text-xs text-danger" role="alert">{linkError}</p>{/if}
      <div class="mt-5 flex justify-end gap-2">
        <AlertDialog.Cancel class="btn">{i18n.t("common.cancel")}</AlertDialog.Cancel>
        <button type="button" class="btn btn-primary" onclick={() => void openLink()}>{i18n.t("lawh.linkOpen")}</button>
      </div>
    </AlertDialog.Content>
  </AlertDialog.Portal>
</AlertDialog.Root>

<Dialog.Root open={lightbox.open} onOpenChange={(o) => { if (!o) lightbox = CLOSED; }}>
  <Dialog.Portal>
    <Dialog.Overlay class="fixed inset-0 z-40 bg-black/80" />
    <Dialog.Content class="fixed inset-6 z-50 flex flex-col dialog-surface" onkeydown={onLightboxKey} data-testid="lawh-lightbox">
      <div class="flex items-center gap-2 border-b border-line px-3 py-2 text-xs">
        <Dialog.Title class="flex-1 truncate font-medium">{current?.alt ?? ""}</Dialog.Title>
        <button type="button" class="icon-btn" aria-label={i18n.t("lawh.zoomOut")} onclick={() => (lightbox = zoomBy(lightbox, -0.5))}><Icon name="minimize" size={14} /></button>
        <span class="w-10 text-center font-mono">{Math.round(lightbox.zoom * 100)}%</span>
        <button type="button" class="icon-btn" aria-label={i18n.t("lawh.zoomIn")} onclick={() => (lightbox = zoomBy(lightbox, 0.5))}><Icon name="maximize" size={14} /></button>
        <Dialog.Close class="icon-btn" aria-label={i18n.t("common.close")}><Icon name="x" size={14} /></Dialog.Close>
      </div>
      <div class="flex min-h-0 flex-1 items-center justify-center overflow-hidden bg-bg">
        {#if current}
          {#if renderMode(current) === "video"}
            <!-- svelte-ignore a11y_media_has_caption -->
            <video src={current.src} controls class="max-h-full max-w-full" style:transform="scale({lightbox.zoom}) translate({lightbox.panX * 100}%, {lightbox.panY * 100}%)"></video>
          {:else}
            <!-- SVG is only ever rendered through <img>, never inlined (scripts cannot run). -->
            <img src={current.src} alt={current.alt} class="max-h-full max-w-full" referrerpolicy="no-referrer" style:transform="scale({lightbox.zoom}) translate({lightbox.panX * 100}%, {lightbox.panY * 100}%)" />
          {/if}
        {/if}
      </div>
    </Dialog.Content>
  </Dialog.Portal>
</Dialog.Root>
