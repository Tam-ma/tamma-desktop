<!--
  "Tam, it's Done." golden stamp brand mark.

  Always renders the exact same Arabic stamp artwork (`badge-11-arabic.svg`
  showing "تمّ" in #f4f2b7) regardless of app language — it is a brand mark,
  never translated. Its accessible label and tooltip follow the active language
  ("Done" in English, "تمّ" in Arabic) and appear on both mouse hover and
  keyboard focus. Plays a single ~400 ms stamp-press animation on mount and
  stays completely static under `prefers-reduced-motion: reduce`.
-->
<script lang="ts">
  import stampArt from "../../../assets/badge-11-arabic.svg";
  import { i18n } from "../../i18n/i18n.svelte";

  let {
    size = 44,
    animate = true,
    interactive = true,
    class: klass = "",
  }: {
    size?: number;
    animate?: boolean;
    interactive?: boolean;
    class?: string;
  } = $props();

  const label = $derived(i18n.t("stamp.done"));

  function prefersReducedMotion(): boolean {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return false;
    try {
      return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    } catch {
      return false;
    }
  }

  const shouldAnimate = $derived(animate && !prefersReducedMotion());
  const tooltipId = `tam-stamp-tip-${Math.random().toString(36).slice(2, 10)}`;

  let hovered = $state(false);
  let focused = $state(false);
  let dismissed = $state(false);
  const showTooltip = $derived(!dismissed && (hovered || focused));
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
<span
  class="tam-stamp-wrap relative inline-flex shrink-0 items-center justify-center rounded-full focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent {klass}"
  role="img"
  aria-label={label}
  aria-describedby={showTooltip ? tooltipId : undefined}
  tabindex={interactive ? 0 : undefined}
  data-testid="tam-stamp"
  data-motion={shouldAnimate ? "animate" : "static"}
  onmouseenter={() => {
    dismissed = false;
    hovered = true;
  }}
  onmouseleave={() => {
    hovered = false;
  }}
  onfocus={() => {
    dismissed = false;
    focused = true;
  }}
  onblur={() => {
    focused = false;
    dismissed = false;
  }}
  onkeydown={(e) => {
    if (e.key === "Escape") dismissed = true;
  }}
>
  <img
    src={stampArt}
    alt=""
    aria-hidden="true"
    width={size}
    height={size}
    draggable="false"
    class="block select-none object-contain {shouldAnimate ? 'tam-stamp-press' : ''}"
    style:width="{size}px"
    style:height="{size}px"
    data-testid="tam-stamp-art"
  />
  {#if showTooltip}
    <span
      id={tooltipId}
      role="tooltip"
      class="pop-surface pointer-events-none absolute bottom-full left-1/2 z-50 mb-1.5 -translate-x-1/2 px-2 py-0.5 text-2xs font-medium whitespace-nowrap text-fg"
    >{label}</span>
  {/if}
</span>

<style>
  .tam-stamp-press {
    animation: tam-stamp-press 400ms cubic-bezier(0.22, 1, 0.36, 1) 1 both;
    transform-origin: center;
  }

  @keyframes tam-stamp-press {
    0% {
      opacity: 0;
      transform: scale(1.38) rotate(-8deg);
    }
    55% {
      opacity: 1;
      transform: scale(0.94) rotate(1.5deg);
    }
    78% {
      transform: scale(1.03) rotate(-0.5deg);
    }
    100% {
      opacity: 1;
      transform: scale(1) rotate(0deg);
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .tam-stamp-press {
      animation: none;
      transform: none;
      opacity: 1;
    }
  }
</style>
